//! Which channels fit the radios of a site best. Its routers look for other
//! networks for that, never two at once, so that people can move to another one.
//! What they found is in memory only, and an admin saves what is proposed.

use crate::auth::{Access, SiteId};
use crate::channels::{self, Verdict};
use crate::config::{SCAN_PROTOCOL, SCAN_TIMEOUT, ask, open_site};
use crate::device::Event;
use crate::events::{self, About};
use crate::http::{Proto, Result, refuse};
use crate::render::{band_of, is_off, scalar, values};
use crate::{App, fleet};
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Extension, Router};
use openwrt_mgmt_proto::portal::{ChannelPlan, EventKind, RadioPlan};
use openwrt_mgmt_proto::settings::{Band, DeviceSettings, SiteSettings};
use openwrt_mgmt_proto::v1::{RadioChannels, Report, WifiScan};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Then, the neighbors may have other channels.
const MAX_AGE: Duration = Duration::from_secs(24 * 3600);

/// What a change costs, as it interrupts everyone and may not be needed. The
/// strongest network that is in the way costs 1.
const CHANGE: f64 = 0.5;
/// On top of that. So one network alone is never a reason to go where there may be
/// radar: the Wi-Fi starts later there, and has to leave when it hears some.
const RADAR: f64 = 0.5;

pub fn routes() -> Router<App> {
    Router::new().route("/api/sites/{id}/channels", get(show).post(start))
}

/// What the routers of each site found.
#[derive(Default)]
pub struct Scans(Mutex<Inner>);

#[derive(Default)]
struct Inner {
    /// Sites with a router that looks for networks right now.
    busy: HashSet<i64>,
    surveys: HashMap<i64, Survey>,
}

#[derive(Clone)]
struct Survey {
    /// The router that is at it, and how many come after it.
    scanning: Option<(i64, usize)>,
    changed: Instant,
    finished_at: i64,
    found: Arc<HashMap<i64, WifiScan>>,
}

/// While it is there, no other router of the site looks for networks.
pub struct Turn {
    app: App,
    site: i64,
}

pub fn take_turn(app: &App, site: i64) -> Result<Turn> {
    if !app.0.scans.0.lock().unwrap().busy.insert(site) {
        return Err(refuse(
            "A router of this site is looking for networks already, wait until it is done",
        ));
    }
    let app = app.clone();
    Ok(Turn { app, site })
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut scans = self.app.0.scans.0.lock().unwrap();
        scans.busy.remove(&self.site);
    }
}

async fn start(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    SiteId(id): SiteId,
) -> Result<StatusCode> {
    let turn = take_turn(&app, id)?;
    let routers: Vec<i64> = sqlx::query_scalar(
        "SELECT id FROM device WHERE site_id = $1 AND approved AND protocol_version >= $2
         ORDER BY hostname, id",
    )
    .bind(id)
    .bind(SCAN_PROTOCOL)
    .fetch_all(&app.0.db)
    .await?;
    let has_wifi = |id: &i64| {
        let report = app.0.online.report(*id);
        report.is_some_and(|r| r.access_points.iter().any(|a| a.frequency_mhz > 0))
    };
    let routers: Vec<i64> = routers.into_iter().filter(has_wifi).collect();
    if routers.is_empty() {
        return Err(refuse(
            "No router of this site is online and has Wi-Fi on the air",
        ));
    }
    let mut tx = app.0.db.begin().await?;
    let kind = EventKind::Scanned;
    events::record(&mut tx, About::Site(id), kind, &access.actor.name, "").await?;
    tx.commit().await?;
    turn.progress(Some((routers[0], routers.len() - 1)), HashMap::new());
    // It takes longer than a request may.
    tokio::spawn(survey(turn, routers));
    Ok(StatusCode::NO_CONTENT)
}

impl Turn {
    fn progress(&self, scanning: Option<(i64, usize)>, found: HashMap<i64, WifiScan>) {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let survey = Survey {
            scanning,
            changed: Instant::now(),
            finished_at: now.map_or(0, |t| t.as_secs() as i64),
            found: Arc::new(found),
        };
        let mut scans = self.app.0.scans.0.lock().unwrap();
        scans.surveys.retain(|_, s| s.changed.elapsed() < MAX_AGE);
        scans.surveys.insert(self.site, survey);
    }
}

async fn survey(turn: Turn, routers: Vec<i64>) {
    let mut found = HashMap::new();
    for (i, router) in routers.iter().enumerate() {
        let waiting = routers.len() - 1 - i;
        turn.progress(Some((*router, waiting)), HashMap::new());
        // One that went away or does not answer is left out of the plan.
        let scan = ask(
            &turn.app,
            *router,
            SCAN_PROTOCOL,
            SCAN_TIMEOUT,
            None,
            Event::ScanWifi,
        );
        if let Ok(scan) = scan.await {
            found.insert(*router, scan);
        }
    }
    turn.progress(None, found);
}

async fn show(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    SiteId(id): SiteId,
) -> Result<Proto<ChannelPlan>> {
    let survey = app.0.scans.0.lock().unwrap().surveys.get(&id).cloned();
    let Some(survey) = survey.filter(|s| s.changed.elapsed() < MAX_AGE) else {
        return Ok(Proto(ChannelPlan::default()));
    };
    if let Some((scanning, waiting)) = survey.scanning {
        return Ok(Proto(ChannelPlan {
            scanning,
            waiting: waiting as u32,
            ..Default::default()
        }));
    }
    let site = open_site(&app, id).await?;
    let known = fleet::known(&app, Some(access.org)).await?.into_iter();
    let routers: Vec<Known> = known
        .filter(|k| k.device.site_id == id && k.device.approved)
        .map(|k| {
            let live = app.0.online.report(k.device.id);
            Known {
                id: k.device.id,
                settings: k.settings,
                online: live.is_some(),
                report: live.unwrap_or(k.report),
            }
        })
        .collect();
    let radios = radios(&site, &routers, &survey.found);
    let best = propose(&radios);
    let now: Vec<u32> = radios.iter().map(|r| r.channel).collect();
    let plans = radios.iter().enumerate().map(|(i, radio)| RadioPlan {
        device_id: radio.device,
        radio: radio.name.clone(),
        band: radio.band.into(),
        channel: radio.channel,
        others: radio.others(&radios, &now, radio.channel).0,
        best_channel: best[i],
        best_others: radio.others(&radios, &best, best[i]).0,
        radar: radio.choices.contains(&(best[i], true)),
        problem: radio.problem.into(),
    });
    Ok(Proto(ChannelPlan {
        finished_at: survey.finished_at,
        radios: plans.collect(),
        ..Default::default()
    }))
}

/// A router of the site.
struct Known {
    id: i64,
    settings: DeviceSettings,
    /// The last one, which has nothing on the air if the router is offline.
    report: Report,
    online: bool,
}

/// One that is on the air.
#[derive(Debug, Default)]
struct Radio {
    device: i64,
    name: String,
    band: Band,
    /// In MHz.
    width: u32,
    channel: u32,
    /// Where it could be, and whether that needs a check for radar.
    choices: Vec<(u32, bool)>,
    /// Why there are none.
    problem: &'static str,
    /// Channel and signal of networks that are not from here.
    heard: Vec<(u32, i32)>,
    /// Other radios of the site that it hears or that hear it, by their index.
    near: Vec<(usize, i32)>,
}

/// How much a network with this signal is in the way, from 0 to 1.
fn weight(signal_dbm: i32) -> f64 {
    (f64::from(signal_dbm + 95) / 40.0).clamp(0.0, 1.0)
}

/// How much two networks share, from 0 to 1.
fn overlap(band: Band, one: (u32, u32), other: (u32, u32)) -> f64 {
    if band == Band::Band2g {
        // Every channel reaches into the four next to it.
        return (1.0 - f64::from(one.0.abs_diff(other.0)) / 5.0).max(0.0);
    }
    let used = channels::used(band, one.0, one.1);
    let shared = channels::used(band, other.0, other.1);
    f64::from(u8::from(used.iter().any(|c| shared.contains(c))))
}

impl Radio {
    /// The networks that would be in the way on a channel: how many, and how much.
    fn others(&self, all: &[Radio], channels: &[u32], channel: u32) -> (u32, f64) {
        // Nobody says how wide theirs are. That is what most have.
        let theirs = self.heard.iter().map(|(c, signal)| ((*c, 80), *signal));
        let near = (self.near.iter()).map(|(i, signal)| ((channels[*i], all[*i].width), *signal));
        let shares =
            |(other, signal)| weight(signal) * overlap(self.band, (channel, self.width), other);
        let shares = theirs.chain(near).map(shares).filter(|s| *s > 0.0);
        shares.fold((0, 0.0), |(n, sum), share| (n + 1, sum + share))
    }

    /// It is between two of the channels that do not reach into each other, such as 7. So it is
    /// in the way of both, and there is no reason to stay.
    fn is_between(&self) -> bool {
        self.band == Band::Band2g
            && (2..=10).contains(&self.channel)
            && !self.choices.is_empty()
            && !self.choices.iter().any(|(c, _)| *c == self.channel)
    }

    fn cost(&self, all: &[Radio], channels: &[u32], (channel, radar): (u32, bool)) -> f64 {
        let change = match channel == self.channel {
            true => 0.0,
            false if self.is_between() => 0.0,
            false if radar => CHANGE + RADAR,
            false => CHANGE,
        };
        self.others(all, channels, channel).1 + change
    }
}

/// The best channel for each radio, which is the one it has unless another one is
/// clearly better. Each step makes the site as a whole better, so this ends.
fn propose(radios: &[Radio]) -> Vec<u32> {
    let mut channels: Vec<u32> = radios.iter().map(|r| r.channel).collect();
    // If one is in the way of two others, it is enough that this one moves.
    let mut order: Vec<usize> = (0..radios.len()).collect();
    let trouble = |i: usize| radios[i].others(radios, &channels, channels[i]).1;
    order.sort_by(|a, b| {
        let between = radios[*b].is_between().cmp(&radios[*a].is_between());
        between.then(trouble(*b).total_cmp(&trouble(*a)))
    });
    // Usually two rounds, but the server must not depend on it.
    for _ in 0..20 {
        let mut changed = false;
        for i in &order {
            let radio = &radios[*i];
            let mut choices = radio.choices.iter().copied();
            let now = choices.find(|c| c.0 == channels[*i]);
            let now = now.unwrap_or((channels[*i], false));
            let (mut best, mut least) = (now.0, radio.cost(radios, &channels, now));
            for choice in &radio.choices {
                let cost = radio.cost(radios, &channels, *choice);
                if cost < least - 1e-6 {
                    (best, least) = (choice.0, cost);
                }
            }
            changed |= best != channels[*i];
            channels[*i] = best;
        }
        if !changed {
            break;
        }
    }
    channels
}

/// The radios of a site that are on the air, and what they hear.
fn radios(site: &SiteSettings, routers: &[Known], found: &HashMap<i64, WifiScan>) -> Vec<Radio> {
    let links = Links::new(routers);
    let mut all = Vec::new();
    for router in routers.iter().filter(|r| r.online) {
        let report = &router.report;
        for section in report.radios.iter().filter(|r| !is_off(r)) {
            let Some(band) = band_of(section) else {
                continue;
            };
            let mut saved = router.settings.radios.iter();
            let saved = saved.find(|r| r.name == section.name);
            if saved.is_some_and(|r| r.disabled) {
                continue;
            }
            let known = channels::known(report, &section.name, channels::country(site, section));
            let mut on_air = (report.access_points.iter())
                .filter(|a| a.frequency_mhz > 0)
                .map(|a| channels::at(a.frequency_mhz))
                // There can be two radios for a band, each for a part of it.
                .filter(|(b, c)| *b == band && known.is_none_or(|k| k.channels.contains(c)));
            let Some((_, on_air)) = on_air.next() else {
                continue;
            };
            let channel = match saved.map_or("", |r| &r.channel) {
                "" => scalar(section, "channel"),
                channel => channel,
            };
            let width = match saved.map_or(0, |r| r.width) {
                0 => channels::width(scalar(section, "htmode")),
                width => width,
            };
            let usual = match known {
                Some(_) => None,
                None => channels::usual(report, section, channels::country(site, section)),
            };
            let known = known.or(usual.as_ref());
            let problem = if links.uses(router, &section.name, band) {
                "Routers are connected through it"
            } else if known.is_none() {
                "The router has not said yet which channels it may use"
            } else if !found
                .get(&router.id)
                .is_some_and(|f| heard(f, report, band))
            {
                "It could not look for other networks"
            } else {
                ""
            };
            let known = known.filter(|_| problem.is_empty());
            all.push(Radio {
                device: router.id,
                name: section.name.clone(),
                band,
                width,
                channel: channel.parse().unwrap_or(on_air),
                choices: known.map_or(Vec::new(), |k| choices(k, band, width)),
                problem,
                ..Default::default()
            });
        }
    }
    listen(&mut all, routers, found);
    all
}

/// Whether the scan has this band.
fn heard(scan: &WifiScan, report: &Report, band: Band) -> bool {
    let mut failed = report
        .access_points
        .iter()
        .filter(|a| scan.failed.contains(&a.interface));
    !failed.any(|a| a.frequency_mhz == 0 || channels::at(a.frequency_mhz).0 == band)
}

/// One channel of each part of the band that is as wide as needed.
fn choices(known: &RadioChannels, band: Band, width: u32) -> Vec<(u32, bool)> {
    let usual = |c: &&u32| match band {
        // Those that do not reach into each other.
        Band::Band2g => [1, 6, 11].contains(*c),
        // On 120 to 128, a router has to listen for ten minutes in many countries.
        Band::Band5g => !channels::used(band, **c, width)
            .iter()
            .any(|c| (120..=128).contains(c)),
        // Where devices look for networks.
        _ => *c % 16 == 5,
    };
    let mut parts = HashSet::new();
    let channels = known.channels.iter().filter(usual);
    let judged =
        channels.filter_map(
            |c| match channels::judge(known, band, &c.to_string(), width)? {
                Verdict::Fine => Some((*c, false)),
                Verdict::Radar => Some((*c, true)),
                Verdict::Forbidden(_) => None,
            },
        );
    judged
        .filter(|(c, _)| parts.insert(channels::used(band, *c, width)))
        .collect()
}

/// Sorts what was found into radios of the site and others.
fn listen(all: &mut [Radio], routers: &[Known], found: &HashMap<i64, WifiScan>) {
    let own: HashMap<&str, i64> = (routers.iter())
        .flat_map(|r| r.report.devices.iter().map(|d| (d.mac.as_str(), r.id)))
        .collect();
    let mut pairs: BTreeMap<(usize, usize), i32> = BTreeMap::new();
    for i in 0..all.len() {
        let (device, band) = (all[i].device, all[i].band);
        let radios_of = |id: i64| {
            let radios = all.iter().enumerate();
            let radios = radios.filter(move |(j, r)| *j != i && r.device == id && r.band == band);
            radios.map(|(j, _)| j).collect::<Vec<_>>()
        };
        let mut near: Vec<(usize, i32)> = Vec::new();
        // Two in one case always hear each other.
        near.extend(radios_of(device).into_iter().map(|j| (j, 0)));
        let mut heard: BTreeMap<(u32, &str), i32> = BTreeMap::new();
        for network in found.get(&device).iter().flat_map(|f| &f.networks) {
            let (at, channel) = channels::at(network.frequency_mhz);
            if at != band {
                continue;
            }
            let signal = network.signal_dbm;
            match own.get(network.bssid.as_str()) {
                Some(id) if *id == device => {}
                Some(id) => near.extend(radios_of(*id).into_iter().map(|j| (j, signal))),
                None => {
                    // The networks of one router differ in the first or the last byte.
                    let who = network.bssid.get(3..14).unwrap_or(&network.bssid);
                    let known = heard.entry((channel, who)).or_insert(signal);
                    *known = signal.max(*known);
                }
            }
        }
        all[i].heard = heard.into_iter().map(|((c, _), s)| (c, s)).collect();
        for (j, signal) in near {
            let known = pairs.entry((i.min(j), i.max(j))).or_insert(signal);
            *known = signal.max(*known);
        }
    }
    for ((i, j), signal) in pairs {
        all[i].near.push((j, signal));
        all[j].near.push((i, signal));
    }
}

/// How routers are connected over Wi-Fi. On another channel, they would have to find
/// each other again, and may be gone for good.
struct Links<'a> {
    /// Radios that join another network, and what it is called. Also of routers that
    /// are offline, as they still have to find the way back.
    joins: Vec<(i64, &'a str, Band, &'a str)>,
    macs: HashMap<&'a str, i64>,
}

impl<'a> Links<'a> {
    fn new(routers: &'a [Known]) -> Self {
        let mut joins = Vec::new();
        for router in routers {
            let wifi = router.report.other_wifi.iter();
            for wifi in wifi.filter(|w| !is_off(w) && !["", "ap"].contains(&scalar(w, "mode"))) {
                let devices = values(wifi, "device");
                for radio in &router.report.radios {
                    if let Some(band) = band_of(radio).filter(|_| devices.contains(&&*radio.name)) {
                        joins.push((router.id, &*radio.name, band, scalar(wifi, "ssid")));
                    }
                }
            }
        }
        let macs = routers.iter();
        let macs = macs.flat_map(|r| r.report.devices.iter().map(|d| (d.mac.as_str(), r.id)));
        Self {
            joins,
            macs: macs.collect(),
        }
    }

    fn uses(&self, router: &Known, radio: &str, band: Band) -> bool {
        let mut joins = self.joins.iter();
        if joins.any(|(id, name, ..)| *id == router.id && *name == radio) {
            return true;
        }
        let other = |id: i64| id != router.id;
        let on_air = router.report.access_points.iter();
        let mut on_air = on_air.filter(|a| channels::at(a.frequency_mhz).0 == band);
        on_air.any(|ap| {
            let mut stations = ap.stations.iter();
            let mut joins = self.joins.iter();
            stations.any(|s| self.macs.get(&*s.mac).is_some_and(|id| other(*id)))
                || joins.any(|(id, _, b, ssid)| other(*id) && *b == band && *ssid == ap.ssid)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::samples::{app_with_router, section};
    use openwrt_mgmt_proto::settings;
    use openwrt_mgmt_proto::v1::{AccessPoint, HeardNetwork, NetworkDevice, Station};

    /// Radios on 2.4 GHz with a channel each, and who hears whom how well.
    fn row(channels: &[u32], near: &[(usize, usize, i32)]) -> Vec<Radio> {
        let mut radios: Vec<Radio> = (channels.iter())
            .map(|channel| Radio {
                channel: *channel,
                band: Band::Band2g,
                width: 20,
                choices: vec![(1, false), (6, false), (11, false)],
                ..Default::default()
            })
            .collect();
        for (i, j, signal) in near {
            radios[*i].near.push((*j, *signal));
            radios[*j].near.push((*i, *signal));
        }
        radios
    }

    /// Alone on 5 GHz with 80 MHz, as in Switzerland.
    fn wide(channel: u32, heard: &[(u32, i32)]) -> Radio {
        Radio {
            channel,
            band: Band::Band5g,
            width: 80,
            choices: vec![(36, false), (52, true), (100, true)],
            heard: heard.to_vec(),
            ..Default::default()
        }
    }

    #[test]
    fn routers_make_room_for_each_other() {
        let all = [(0, 1, -50), (1, 2, -50), (0, 2, -50)];
        let mut found = propose(&row(&[1, 1, 1], &all));
        found.sort();
        assert_eq!(found, [1, 6, 11]);
        // Only the one in the middle has to move.
        let line = [(0, 1, -50), (1, 2, -50)];
        assert_eq!(propose(&row(&[6, 6, 6], &line)), [6, 1, 6]);
        // A fourth one shares with the one it hears least.
        let mut four = all.to_vec();
        four.extend([(0, 3, -80), (1, 3, -50), (2, 3, -50)]);
        assert_eq!(propose(&row(&[1, 6, 11, 11], &four)), [1, 6, 11, 1]);
    }

    #[test]
    fn what_is_there_stays_without_a_clear_gain() {
        assert_eq!(propose(&row(&[1, 1], &[(0, 1, -85)])), [1, 1]);
        assert_eq!(propose(&row(&[1, 1], &[])), [1, 1]);
        // Nobody else uses it, so there is no reason to leave it.
        assert_eq!(propose(&row(&[13], &[])), [13]);
        let mut alone = row(&[3], &[]);
        alone[0].heard = vec![(1, -40), (6, -40)];
        assert_eq!(propose(&alone), [11]);
        // All are just as bad.
        alone[0].channel = 6;
        alone[0].heard = vec![(1, -60), (6, -60), (11, -60)];
        assert_eq!(propose(&alone), [6]);
    }

    #[test]
    fn a_radio_that_has_to_stay_makes_others_move() {
        let mut radios = row(&[1, 1], &[(0, 1, -50)]);
        radios[0].choices.clear();
        assert_eq!(propose(&radios), [1, 6]);
        radios[1].choices.clear();
        assert_eq!(propose(&radios), [1, 1]);
    }

    #[test]
    fn radar_channels_need_a_clear_gain() {
        let on = |channel, heard: &[(u32, i32)]| propose(&[wide(channel, heard)])[0];
        // However strong it is, and on any part of the wide channel.
        assert_eq!(on(36, &[(44, -30)]), 36);
        assert_eq!(on(36, &[(36, -30), (40, -60), (149, -30)]), 52);
        assert_eq!(on(36, &[(36, -30), (40, -60), (60, -70)]), 100);
        // It works there already.
        assert_eq!(on(100, &[]), 100);
        assert_eq!(on(100, &[(100, -30)]), 36);
    }

    #[test]
    fn large_sites_end_too() {
        let near: Vec<_> = (0..400)
            .flat_map(|i| (1..12).map(move |d| (i, i + d, -40 - 4 * d as i32)))
            .filter(|(_, j, _)| *j < 400)
            .collect();
        let radios = row(&[1; 400], &near);
        let found = propose(&radios);
        let sum = |channels: &[u32]| -> f64 {
            let all = radios.iter().enumerate();
            all.map(|(i, r)| r.others(&radios, channels, channels[i]).1)
                .sum()
        };
        assert!(sum(&found) < sum(&[1; 400]) / 3.0);
    }

    #[test]
    fn only_what_the_radio_may_use() {
        let known = |channels: &[u32], radar: &[u32]| RadioChannels {
            channels: channels.to_vec(),
            radar: radar.to_vec(),
            ..Default::default()
        };
        let low = known(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10], &[]);
        assert_eq!(choices(&low, Band::Band2g, 20), [(1, false), (6, false)]);
        let radar: Vec<u32> = (52..=64).step_by(4).chain((100..=140).step_by(4)).collect();
        let mut all = vec![36, 40, 44, 48];
        all.extend(&radar);
        let europe = known(&all, &radar);
        assert_eq!(
            choices(&europe, Band::Band5g, 80),
            [(36, false), (52, true), (100, true)]
        );
        assert_eq!(choices(&europe, Band::Band5g, 160), [(36, true)]);
        assert_eq!(choices(&europe, Band::Band5g, 20).len(), 16);
        let six: Vec<u32> = (1..=93).step_by(4).collect();
        let six = choices(&known(&six, &[]), Band::Band6g, 160);
        assert_eq!(six, [(5, false), (37, false), (69, false)]);
    }

    fn router(id: i64, channel: &str) -> Known {
        let options = [("band", "2g"), ("channel", channel), ("country", "CH")];
        Known {
            id,
            settings: DeviceSettings::default(),
            online: true,
            report: Report {
                radios: vec![section("wifi-device", "radio0", &options)],
                radio_channels: vec![RadioChannels {
                    radio: "radio0".into(),
                    country: "CH".into(),
                    channels: (1..=13).collect(),
                    radar: vec![],
                    ..Default::default()
                }],
                access_points: vec![AccessPoint {
                    interface: "phy0-ap0".into(),
                    ssid: "Home".into(),
                    frequency_mhz: 2437,
                    channel: 6,
                    ..Default::default()
                }],
                devices: vec![NetworkDevice {
                    mac: format!("02:00:00:00:00:0{id}"),
                    ..Default::default()
                }],
                ..Default::default()
            },
        }
    }

    fn scan(networks: &[(&str, u32, i32)]) -> WifiScan {
        let network = |(bssid, frequency_mhz, signal_dbm): &(&str, u32, i32)| HeardNetwork {
            bssid: bssid.to_string(),
            frequency_mhz: *frequency_mhz,
            signal_dbm: *signal_dbm,
            ..Default::default()
        };
        WifiScan {
            networks: networks.iter().map(network).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn tells_radios_of_the_site_from_others() {
        let routers = [router(1, "auto"), router(2, "11"), router(3, "1")];
        let one = scan(&[
            ("02:00:00:00:00:02", 2462, -70),
            ("0a:11:22:33:44:50", 2412, -80),
            // Its network for guests.
            ("0e:11:22:33:44:51", 2412, -75),
            ("0a:11:22:33:44:52", 5180, -40),
        ]);
        let two = scan(&[("02:00:00:00:00:01", 2437, -60)]);
        let found = HashMap::from([(1, one), (2, two)]);
        let all = radios(&SiteSettings::default(), &routers, &found);
        let channels: Vec<_> = all.iter().map(|r| r.channel).collect();
        assert_eq!(channels, [6, 11, 1]);
        assert_eq!(all[0].heard, [(1, -75)]);
        assert_eq!(all[0].near, [(1, -60)]);
        assert_eq!(all[1].near, [(0, -60)]);
        // This one did not listen.
        assert!(all[1].problem.is_empty() && all[2].choices.is_empty());
        assert!(all[2].problem.contains("could not look"));
    }

    #[test]
    fn leaves_out_what_nobody_knows_enough_about() {
        let site = |country: &str| SiteSettings {
            country: country.into(),
            ..Default::default()
        };
        let look = |router: Known, site: SiteSettings, scan| {
            let all = radios(&site, &[router], &HashMap::from([(1, scan)]));
            all.first().map(|r| (r.channel, r.problem))
        };
        let first = || router(1, "1");
        let heard = || scan(&[]);
        assert_eq!(look(first(), site(""), heard()), Some((1, "")));
        // It may use others there.
        let abroad = look(first(), site("US"), heard()).unwrap();
        assert!(abroad.1.contains("not said yet"));
        let mut failed = heard();
        failed.failed = vec!["phy0-ap0".into()];
        assert!(look(first(), site(""), failed).unwrap().1.contains("look"));

        // What is saved counts, also before it is applied.
        let mut other = first();
        let radio = |channel: &str, disabled| settings::Radio {
            name: "radio0".into(),
            channel: channel.into(),
            disabled,
            ..Default::default()
        };
        other.settings.radios = vec![radio("11", false)];
        assert_eq!(look(other, site(""), heard()), Some((11, "")));
        let mut other = first();
        other.settings.radios = vec![radio("auto", false)];
        assert_eq!(look(other, site(""), heard()), Some((6, "")));
        let mut other = first();
        other.settings.radios = vec![radio("", true)];
        assert_eq!(look(other, site(""), heard()), None);
        let mut silent = first();
        silent.report.access_points.clear();
        assert_eq!(look(silent, site(""), heard()), None);
    }

    /// As with a real pair: both have hardware from the US, and disturb each other.
    #[test]
    fn plans_for_radios_with_a_country_of_their_own() {
        let from_us = |id, channel: &str, mhz| {
            let mut router = router(id, channel);
            router.report.radio_channels[0].country = "US".into();
            router.report.access_points[0].frequency_mhz = mhz;
            router
        };
        let site = SiteSettings {
            country: "CH".into(),
            ..Default::default()
        };
        let routers = [from_us(1, "6", 2437), from_us(2, "7", 2442)];
        let one = scan(&[
            ("02:00:00:00:00:02", 2442, -45),
            ("0a:11:22:33:44:50", 2412, -60),
        ]);
        let two = scan(&[
            ("02:00:00:00:00:01", 2437, -45),
            ("0a:11:22:33:44:50", 2412, -60),
        ]);
        let found = HashMap::from([(1, one), (2, two)]);
        let all = radios(&site, &routers, &found);
        assert!(all.iter().all(|r| r.problem.is_empty()));
        // Not 12 or 13, which it reports too.
        let choices: Vec<u32> = all[0].choices.iter().map(|(c, _)| *c).collect();
        assert_eq!(choices, [1, 6, 11]);
        // Only the one on 7 moves, as nothing else is in the way of 6.
        assert_eq!(propose(&all), [6, 11]);

        // The router does not run with this country yet, or its kernel does not know it.
        let mut before = from_us(1, "6", 2437);
        before.report.radios = vec![section(
            "wifi-device",
            "radio0",
            &[("band", "2g"), ("channel", "6"), ("country", "US")],
        )];
        let mut waits = from_us(1, "6", 2437);
        waits.report.radio_channels[0].country = "00".into();
        for router in [before, waits] {
            let found = HashMap::from([(1, scan(&[]))]);
            let all = radios(&site, &[router], &found);
            assert!(all[0].problem.contains("not said yet"));
        }
    }

    #[test]
    fn links_between_routers_stay() {
        let left_out = |routers: &[Known]| -> Vec<bool> {
            let found = routers.iter().map(|r| (r.id, scan(&[]))).collect();
            let all = radios(&SiteSettings::default(), routers, &found);
            all.iter()
                .map(|r| r.problem.contains("connected"))
                .collect()
        };
        let joins = |mode: &str, ssid: &str| {
            let mut router = router(2, "auto");
            let options = [("device", "radio0"), ("mode", mode), ("ssid", ssid)];
            router.report.other_wifi = vec![section("wifi-iface", "up", &options)];
            router
        };
        assert_eq!(left_out(&[router(1, "1"), joins("ap", "Home")]), [false; 2]);
        assert_eq!(left_out(&[router(1, "1"), joins("sta", "Home")]), [true; 2]);
        // To the neighbors.
        assert_eq!(
            left_out(&[router(1, "1"), joins("sta", "Café")]),
            [false, true]
        );
        // It has to find the way back.
        let mut offline = joins("sta", "Home");
        offline.online = false;
        assert_eq!(left_out(&[router(1, "1"), offline]), [true]);
        // However it is set up.
        let mut upstream = router(1, "1");
        upstream.report.access_points[0].stations = vec![Station {
            mac: "02:00:00:00:00:02".into(),
            ..Default::default()
        }];
        assert_eq!(left_out(&[upstream, router(2, "1")]), [true, false]);
    }

    #[sqlx::test]
    async fn only_one_router_of_a_site_listens(db: sqlx::PgPool) {
        let (app, device) = app_with_router(&db).await;
        let add = "INSERT INTO device (org_id, site_id, public_key, approved, hostname)
             SELECT org_id, site_id, 'x', true, 'second' FROM device RETURNING id";
        let second: i64 = sqlx::query_scalar(add).fetch_one(&db).await.unwrap();
        let old = "UPDATE device SET protocol_version = 9 RETURNING site_id, org_id";
        let (site, org): (i64, i64) = sqlx::query_as(old).fetch_one(&db).await.unwrap();
        let access = Access::for_tests(org);
        let begin = || start(State(app.clone()), Extension(access.clone()), SiteId(site));
        let look = async || {
            let plan = show(State(app.clone()), Extension(access.clone()), SiteId(site)).await;
            plan.ok().unwrap().0
        };
        // Nobody is there.
        assert!(begin().await.is_err());
        assert_eq!(look().await, ChannelPlan::default());

        let mut one = app.0.online.pretend(device, router(1, "1").report);
        let mut two = app.0.online.pretend(second, router(2, "1").report);
        begin().await.ok().unwrap();
        assert!(begin().await.is_err() && take_turn(&app, site).is_err());
        let Some(Event::ScanWifi(answer)) = one.recv().await else {
            panic!("not asked");
        };
        assert!(two.try_recv().is_err());
        let plan = look().await;
        assert_eq!((plan.scanning, plan.waiting), (device, 1));
        let _ = answer.send(scan(&[("02:00:00:00:00:02", 2437, -50)]));
        let Some(Event::ScanWifi(answer)) = two.recv().await else {
            panic!("not asked");
        };
        assert_eq!(look().await.scanning, second);
        let _ = answer.send(scan(&[]));
        while look().await.scanning != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let plan = look().await;
        assert!(plan.finished_at > 0 && take_turn(&app, site).is_ok());
        let of = |r: &RadioPlan| (r.channel, r.others, r.best_channel, r.best_others);
        let found: Vec<_> = plan.radios.iter().map(of).collect();
        assert_eq!(found, [(1, 1, 6, 0), (1, 1, 1, 0)]);
    }
}
