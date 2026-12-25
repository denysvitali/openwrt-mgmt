//! Going back to what a router had before.
//!
//! A revision only has what the server wanted. What it took from the router's
//! own config is stored next to it, so that going back to an earlier one, or to
//! before the first, puts that in place again.

use crate::auth::{Access, DeviceId};
use crate::config::{diff, load_device, open_site};
use crate::fleet::Start;
use crate::fleet::{self, Change};
use crate::http::{Body, Error, Proto, Result, missing, refuse};
use crate::render::{original, scalar};
use crate::review::{describe, review};
use crate::{App, connections, render, rollout};
use axum::Extension;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use openwrt_mgmt_proto::policy;
use openwrt_mgmt_proto::portal::{RestoreRequest, RevisionDetail};
use openwrt_mgmt_proto::v1::{Apply, Option as UciOption, Package, Report, Section};
use std::collections::BTreeMap;

/// Its number, state and config, and what it replaced.
type Row = (i64, String, Vec<u8>, Option<Vec<u8>>);

struct Step {
    /// What the router has from the server.
    current: Apply,
    config: Apply,
    /// What stays as it is, and why.
    warnings: Vec<String>,
}

/// What it takes to go back to a revision. 0 is before the first one.
async fn step(app: &App, id: i64, number: i64, router: &Report) -> Result<Step> {
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT number, state, config, replaced FROM revision
         WHERE device_id = $1 AND (state IN ('applied', 'sent') OR number IN (1, $2))
         ORDER BY number DESC",
    )
    .bind(id)
    .bind(number)
    .fetch_all(&app.0.db)
    .await?;
    let (mut current, mut wanted, mut replaced) = (None, None, Vec::new());
    for (n, state, config, own) in &rows {
        let open = || fleet::open_revision(app, id, *n, config).map_err(refuse);
        if *n == number {
            wanted = Some(open()?);
        }
        if state == "applied" && current.is_none() {
            current = Some(open()?);
        }
        // One that was only sent may be live by the time the router gets this.
        if *n > number && ["applied", "sent"].contains(&state.as_str()) {
            let own = own.as_ref().map(|o| fleet::open_replaced(app, id, *n, o));
            replaced.extend(own.transpose().map_err(refuse)?);
        }
    }
    // Without the first ones, nobody knows what was there before.
    if number == 0 && rows.last().is_some_and(|(n, ..)| *n == 1) {
        wanted = Some(Apply::default());
    }
    let wanted = wanted.ok_or_else(|| missing("revision"))?;
    let (mut config, warnings) = with_own(wanted, replaced, router);
    render::complete_password_networks(&mut config);
    Ok(Step {
        current: current.unwrap_or_default(),
        config,
        warnings,
    })
}

/// The number of the first revision that someone may know. Those from before a router came
/// to its site have the config of another one.
pub async fn first_known(app: &App, access: &Access, id: i64) -> Result<i64> {
    if access.sites().is_none() {
        return Ok(0);
    }
    let last: Option<i64> = sqlx::query_scalar(
        "SELECT max(number) FROM revision JOIN device ON device.id = device_id
         WHERE device_id = $1 AND created_at <= came_at",
    )
    .bind(id)
    .fetch_one(&app.0.db)
    .await?;
    Ok(last.map_or(0, |number| number + 1))
}

async fn check_known(app: &App, access: &Access, id: i64, number: i64) -> Result<()> {
    match number >= first_known(app, access, id).await? {
        true => Ok(()),
        false => Err(missing("revision")),
    }
}

pub async fn show(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    DeviceId(id): DeviceId,
    Path((_, number)): Path<(i64, i64)>,
) -> Result<Proto<RevisionDetail>> {
    check_known(&app, &access, id, number).await?;
    let device = load_device(&app, id).await?;
    let site = open_site(&app, device.site).await?;
    let step = step(&app, id, number, &device.report).await?;
    let before = render::before(&step.current, &step.config, &device.report);
    let mut review = review(
        &site,
        &device.settings,
        &device.report,
        &before,
        &step.config,
    );
    review.warnings.extend(step.warnings);
    Ok(Proto(RevisionDetail {
        diff: diff(&before, &step.config, &device.settings),
        summary: review.summary,
        warnings: review.warnings,
    }))
}

pub async fn restore(
    State(app): State<App>,
    Extension(access): Extension<Access>,
    DeviceId(id): DeviceId,
    Path((_, number)): Path<(i64, i64)>,
    Body(request): Body<RestoreRequest>,
) -> Result<StatusCode> {
    check_known(&app, &access, id, number).await?;
    rollout::check_decided(&app, access.org, &[id]).await?;
    rollout::check_own(&app, &access, &[id]).await?;
    let (change, current) = change_to(&app, id, number, request.overwrite).await?;
    let [old, new] = [&current, &change.config].map(|c| c.tailscale.as_ref());
    connections::check_own(&access, old, new)?;
    fleet::roll_out(&app, vec![change], &access.actor.name, None, Start::Now)
        .await
        .map_err(Error::Internal)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Brings a router back to a revision. 0 is before the first one. Also returns what it has.
pub async fn change_to(
    app: &App,
    id: i64,
    number: i64,
    overwrite: bool,
) -> Result<(Change, Apply)> {
    let device = load_device(app, id).await?;
    fleet::check_control(&device.report).map_err(refuse)?;
    if device.applied_revision == fleet::NOT_HEARD {
        return Err(refuse(fleet::NOT_HEARD_YET));
    }
    let step = step(app, id, number, &device.report).await?;
    if !device.password_networks && policy::has_password_networks(&step.config.packages) {
        return Err(refuse(fleet::NO_PASSWORD_NETWORKS));
    }
    let change = Change {
        device: id,
        replaced: render::replaced(&step.current, &step.config, &device.report),
        config: step.config,
        overwrite,
    };
    Ok((change, step.current))
}

/// Adds what the router had itself to the config of a revision. `replaced` is
/// what later ones took from it, the newest first. Also returns what stays as
/// it is, and why.
pub fn with_own(mut config: Apply, replaced: Vec<Apply>, router: &Report) -> (Apply, Vec<String>) {
    let mut own: BTreeMap<String, BTreeMap<String, Section>> = BTreeMap::new();
    for package in replaced.into_iter().flat_map(|r| r.packages) {
        let own = own.entry(package.name).or_default();
        for section in package.sections {
            match own.get_mut(&section.name) {
                Some(later) if section.patch => set(later, &section.options),
                _ => drop(own.insert(section.name.clone(), section)),
            }
        }
    }
    for (name, own) in own {
        let sections = match config.packages.iter_mut().find(|p| p.name == name) {
            Some(package) => &mut package.sections,
            None => {
                let sections = Vec::new();
                config.packages.push(Package { name, sections });
                &mut config.packages.last_mut().expect("just added").sections
            }
        };
        for mut section in own.into_values() {
            // It stays once the server has nothing to do with it anymore.
            section.adopt = !section.patch;
            match sections.iter_mut().find(|s| s.name == section.name) {
                // The revision has all of it, or none.
                Some(known) if !known.patch => {}
                Some(known) => {
                    set(&mut section, &known.options);
                    *known = section;
                }
                None => sections.push(section),
            }
        }
    }

    let mut warnings = Vec::new();
    for package in &mut config.packages {
        let (sections, package) = (&mut package.sections, &package.name);
        sections.retain_mut(|section| {
            if !section.adopt && !section.patch {
                return true;
            }
            let now = original(router, package, section);
            let label = match scalar(now.unwrap_or(section), "name") {
                "" => &section.name,
                label => label,
            };
            let what = describe(&section.r#type, label);
            section.fingerprint = now.map(|s| s.fingerprint.clone()).unwrap_or_default();
            if let Some(now) = now.filter(|_| section.adopt && section.r#type == "wifi-device") {
                keep_unknown(section, now);
            }
            if section.patch && now.is_none() {
                warnings.push(format!(
                    "Leaves out {what}, because it is not on the router anymore."
                ));
                return false;
            }
            if section.adopt && section.options.iter().any(|o| o.hidden) {
                warnings.push(format!(
                    "Does not bring back {what}, because the server does not know all of it."
                ));
                return false;
            }
            for option in section.options.extract_if(.., |o| o.hidden) {
                warnings.push(format!(
                    "The {} of {what} stays as it is, because the server does not know the old one.",
                    option.name
                ));
            }
            section.adopt || !section.options.is_empty()
        });
    }
    config.packages.retain(|p| !p.sections.is_empty());
    (config, warnings)
}

/// Radios used to be taken over as a whole, but agents refuse options they do
/// not know. If there are any, this only changes the others.
fn keep_unknown(radio: &mut Section, now: &Section) {
    let allowed = policy::allowed("wireless", &radio.r#type).unwrap_or_default();
    let known = |o: &UciOption| allowed.contains(&o.name.as_str());
    if radio.options.iter().chain(&now.options).all(known) {
        return;
    }
    radio.options.retain(known);
    for option in now.options.iter().filter(|o| known(o)) {
        if !radio.options.iter().any(|o| o.name == option.name) {
            radio.options.push(UciOption {
                name: option.name.clone(),
                ..Default::default()
            });
        }
    }
    (radio.adopt, radio.patch) = (false, true);
}

/// Gives options of a section the value they have in `options`, or none.
fn set(section: &mut Section, options: &[UciOption]) {
    for option in options {
        section.options.retain(|o| o.name != option.name);
        if section.patch || option.hidden || option.value.is_some() {
            section.options.push(option.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::texts;
    use crate::samples::{package, section};
    use openwrt_mgmt_proto::v1::option::Value;

    /// Without a value, the option goes away.
    fn patch(kind: &str, name: &str, options: &[(&str, &str)]) -> Section {
        let mut section = section(kind, name, options);
        section.patch = true;
        for option in &mut section.options {
            option.value = option
                .value
                .take()
                .filter(|v| *v != Value::Scalar("".into()));
        }
        section
    }

    fn adopt(kind: &str, name: &str, options: &[(&str, &str)]) -> Section {
        Section {
            adopt: true,
            ..section(kind, name, options)
        }
    }

    fn remove(kind: &str, name: &str) -> Section {
        Section {
            remove: true,
            ..section(kind, name, &[])
        }
    }

    fn router() -> Report {
        let lan = [("ipaddr", "192.168.1.1/24"), ("mtu", "1500")];
        let tv = [("name", "tv"), ("ip", "192.168.1.20")];
        let nas = [("name", "nas"), ("ip", "192.168.1.30")];
        let radio = [("type", "mac80211"), ("channel", "1"), ("disabled", "1")];
        let config = vec![
            package("network", vec![section("interface", "lan", &lan)]),
            package(
                "dhcp",
                vec![section("host", "tv", &tv), section("host", "nas", &nas)],
            ),
            package(
                "wireless",
                vec![
                    section("wifi-device", "radio0", &radio),
                    section("wifi-iface", "own", &[("ssid", "Home")]),
                ],
            ),
        ];
        Report {
            config,
            ..Default::default()
        }
    }

    fn apply(packages: Vec<Package>) -> Apply {
        Apply {
            packages,
            ..Default::default()
        }
    }

    /// Does what the agent does.
    fn run(mut router: Report, old: &Apply, new: &Apply) -> Report {
        for package in &mut router.config {
            let of = |apply: &Apply| -> Vec<Section> {
                let packages = apply.packages.iter().filter(|p| p.name == package.name);
                packages.flat_map(|p| p.sections.clone()).collect()
            };
            let (old, new) = (of(old), of(new));
            let sections = &mut package.sections;
            for old in old.iter().filter(|s| !s.adopt && !s.patch && !s.remove) {
                sections.retain(|s| s.name != old.name || new.iter().any(|n| n.name == s.name));
            }
            for wanted in new {
                let found = sections.iter().position(|s| s.name == wanted.name);
                match found {
                    Some(i) if wanted.remove => drop(sections.remove(i)),
                    Some(i) if wanted.patch => set(&mut sections[i], &wanted.options),
                    Some(i) => sections[i] = wanted,
                    None if wanted.remove => {}
                    None => {
                        assert!(!wanted.patch, "{} is gone", wanted.name);
                        sections.push(wanted);
                    }
                }
            }
        }
        router
    }

    fn show(router: &Report) -> BTreeMap<&str, BTreeMap<&str, String>> {
        let sections = router.config.iter().flat_map(|p| &p.sections);
        let text = |s: &Section| format!("{} {:?}", s.r#type, texts(s));
        let mut shown: BTreeMap<&str, BTreeMap<&str, String>> = BTreeMap::new();
        for section in sections {
            let kind = shown.entry(&section.r#type).or_default();
            kind.insert(&section.name, text(section));
        }
        shown
    }

    #[test]
    fn every_step_can_be_taken_back() {
        let steps = [
            // A site brings its Wi-Fi, and an admin changes the LAN.
            apply(vec![
                package(
                    "wireless",
                    vec![
                        adopt(
                            "wifi-device",
                            "radio0",
                            &[("type", "mac80211"), ("channel", "6"), ("country", "CH")],
                        ),
                        patch("wifi-iface", "own", &[("disabled", "1")]),
                        section("wifi-iface", "mgw1_radio0", &[("ssid", "Home")]),
                    ],
                ),
                package(
                    "network",
                    vec![patch(
                        "interface",
                        "lan",
                        &[("ipaddr", "10.0.0.1/24"), ("mtu", ""), ("dns", "10.0.0.9")],
                    )],
                ),
                package("dhcp", vec![patch("host", "nas", &[("ip", "10.0.0.30")])]),
            ]),
            // One value changes, others are left to the router. Of two fixed
            // addresses, the site has its own.
            apply(vec![
                package(
                    "network",
                    vec![patch("interface", "lan", &[("ipaddr", "10.0.0.2/24")])],
                ),
                package(
                    "dhcp",
                    vec![
                        remove("host", "tv"),
                        remove("host", "nas"),
                        section("host", "mgh2", &[("name", "tv"), ("ip", "10.0.0.20")]),
                    ],
                ),
            ]),
            // Radios are not taken over anymore, only what the site needs of them.
            apply(vec![package(
                "wireless",
                vec![
                    patch(
                        "wifi-device",
                        "radio0",
                        &[("channel", "11"), ("disabled", "")],
                    ),
                    section("wifi-iface", "mgw1_radio0", &[("ssid", "Home")]),
                ],
            )]),
            // The server has nothing to do with this router for a while.
            apply(vec![]),
            apply(vec![
                package(
                    "network",
                    vec![patch(
                        "interface",
                        "lan",
                        &[("ipaddr", ""), ("mtu", "1400"), ("dns", "10.0.0.8")],
                    )],
                ),
                package(
                    "wireless",
                    vec![
                        patch("wifi-iface", "own", &[("disabled", "0")]),
                        patch(
                            "wifi-device",
                            "radio0",
                            &[("country", "DE"), ("txpower", "10")],
                        ),
                    ],
                ),
            ]),
        ];
        let mut states = vec![router()];
        let mut current = Apply::default();
        let mut replaced = Vec::new();
        for step in &steps {
            let now = states.last().unwrap();
            replaced.push(render::replaced(&current, step, now));
            states.push(run(now.clone(), &current, step));
            current = step.clone();
        }

        for number in 0..=steps.len() {
            let wanted = match number {
                0 => Apply::default(),
                n => steps[n - 1].clone(),
            };
            let later = replaced[number..].iter().rev().cloned().collect();
            let now = states.last().unwrap().clone();
            let (config, warnings) = with_own(wanted, later, &now);
            assert_eq!(warnings, [""; 0]);
            assert_eq!(
                show(&run(now, &current, &config)),
                show(&states[number]),
                "revision {number}"
            );
        }

        // Letting go afterwards changes nothing anymore.
        let now = states.last().unwrap().clone();
        let later = replaced.iter().rev().cloned().collect();
        let (first, _) = with_own(Apply::default(), later, &now);
        let back = run(now, &current, &first);
        let released = run(back.clone(), &first, &Apply::default());
        assert_eq!(show(&released), show(&back));
    }

    #[test]
    fn a_radio_keeps_what_agents_refuse() {
        let mut now = router();
        let options = &mut now.config[2].sections[0].options;
        options.extend(section("", "", &[("noscan", "1"), ("txpower", "10")]).options);
        // From when radios were taken over as a whole.
        let old = [("type", "mac80211"), ("channel", "6"), ("country", "CH")];
        let radio = adopt("wifi-device", "radio0", &old);
        let old = apply(vec![package("wireless", vec![radio])]);
        let (config, warnings) = with_own(old, Vec::new(), &now);
        assert_eq!((policy::check(&config), warnings.len()), (Ok(()), 0));
        let after = run(now, &Apply::default(), &config);
        let radio = &after.config[2].sections[0];
        let values = ["noscan", "channel", "country", "txpower", "disabled"];
        let values = values.map(|name| scalar(radio, name));
        assert_eq!(values, ["1", "6", "CH", "", ""]);
    }

    #[test]
    fn what_is_not_known_stays() {
        let hidden = |name: &str| UciOption {
            name: name.into(),
            hidden: true,
            ..Default::default()
        };
        let mut router = router();
        router.config[0].sections[0]
            .options
            .push(hidden("password"));
        router.config[1].sections[0].options.push(hidden("script"));
        let step = apply(vec![
            package(
                "network",
                vec![patch(
                    "interface",
                    "lan",
                    &[("password", "new secret"), ("mtu", "1400")],
                )],
            ),
            package(
                "dhcp",
                vec![
                    remove("host", "tv"),
                    patch("host", "nas", &[("ip", "192.168.1.31")]),
                ],
            ),
        ]);
        let replaced = render::replaced(&Apply::default(), &step, &router);
        let mut now = run(router, &Apply::default(), &step);
        now.config[1].sections.retain(|s| s.name != "nas");
        let (config, warnings) = with_own(Apply::default(), vec![replaced], &now);
        assert_eq!(
            warnings,
            [
                "Leaves out the fixed address of nas, because it is not on the router anymore.",
                "Does not bring back the fixed address of tv, because the server does not know \
                 all of it.",
                "The password of the network lan stays as it is, because the server does not know \
                 the old one.",
            ]
        );
        assert_eq!(config.packages.len(), 1);
        let lan = &config.packages[0].sections[0];
        assert_eq!((lan.options.len(), scalar(lan, "mtu")), (1, "1500"));
    }
}
