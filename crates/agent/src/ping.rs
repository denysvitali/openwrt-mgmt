//! Packet loss and delay on the way to the internet. Only asks machines the
//! router talks to anyway: its gateway, its DNS server and our server.

use crate::metrics::Output;
use openwrt_mgmt_proto::v1::Report;
use std::collections::BTreeMap;
use std::io::Read;
use std::net::IpAddr;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// One a second, so each lost one is about 3%.
const COUNT: &str = "30";
/// In seconds, for all of them together.
const DEADLINE: &str = "40";
/// It should have ended by itself long before.
const STUCK: Duration = Duration::from_secs(120);

pub struct Pings {
    server: String,
    targets: BTreeMap<&'static str, Target>,
}

struct Target {
    host: String,
    /// Many never answer, which says nothing about the connection.
    answers: bool,
    running: Option<(Instant, Child)>,
}

#[derive(Debug, PartialEq)]
struct Answers {
    /// From 0 to 1.
    loss: f64,
    /// Average and longest, in seconds. Nothing if all were lost.
    times: Option<(f64, f64)>,
}

impl Pings {
    pub fn new(server: &str) -> Self {
        Self {
            server: server.into(),
            targets: BTreeMap::new(),
        }
    }

    /// Takes what the last round found and starts the next one. Never waits:
    /// the agent has more important things to do.
    pub fn measure(&mut self, report: &Report, out: &mut Output) {
        let wanted = targets(report, &self.server);
        self.targets.retain(|name, target| {
            let keep = wanted.get(name) == Some(&target.host);
            if !keep {
                target.stop();
            }
            keep
        });
        let (mut loss, mut average, mut longest) = (vec![], vec![], vec![]);
        for (name, host) in wanted {
            let target = self.targets.entry(name).or_insert_with(|| Target {
                host,
                answers: false,
                running: None,
            });
            if let Some(answers) = target.finish() {
                target.answers |= answers.times.is_some();
                if target.answers {
                    let attributes = || vec![("ping.target", name.to_string())];
                    loss.push((attributes(), answers.loss));
                    if let Some((mean, max)) = answers.times {
                        average.push((attributes(), mean));
                        longest.push((attributes(), max));
                    }
                }
            }
            if target.running.is_none() {
                target.start();
            }
        }
        out.gauge("ping.loss", "1", loss);
        out.gauge("ping.time.average", "s", average);
        out.gauge("ping.time.longest", "s", longest);
    }
}

impl Target {
    fn start(&mut self) {
        let child = Command::new("ping")
            .args(["-q", "-c", COUNT, "-w", DEADLINE, "--", &self.host])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        self.running = child.ok().map(|child| (Instant::now(), child));
    }

    fn stop(&mut self) {
        if let Some((_, mut child)) = self.running.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// The result, once it is there.
    fn finish(&mut self) -> Option<Answers> {
        let (since, child) = self.running.as_mut()?;
        if let Ok(None) = child.try_wait() {
            if since.elapsed() > STUCK {
                self.stop();
            }
            return None;
        }
        let (_, mut child) = self.running.take()?;
        let mut text = String::new();
        // It has ended, and says little enough to fit into the pipe.
        child.stdout.take()?.read_to_string(&mut text).ok()?;
        parse(&text)
    }
}

/// Without those that have the same address as one before.
fn targets(report: &Report, server: &str) -> BTreeMap<&'static str, String> {
    // The kernel needs to know the interface for link-local ones.
    let usable = |a: &&String| match a.parse() {
        Ok(IpAddr::V4(ip)) => !ip.is_loopback() && !ip.is_unspecified(),
        Ok(IpAddr::V6(ip)) => !ip.is_loopback() && !ip.is_unicast_link_local(),
        Err(_) => false,
    };
    let mut uplinks = report.interfaces.iter().filter(|i| i.up);
    let uplink = uplinks.find(|i| i.gateways.iter().any(|g| usable(&g)));
    let gateway = uplink.and_then(|i| i.gateways.iter().find(usable));
    let dns = uplink.and_then(|i| i.dns.iter().find(|d| usable(d) && Some(*d) != gateway));
    let server = Some(server).filter(|s| ![gateway, dns].iter().flatten().any(|a| a == s));
    [
        ("gateway", gateway.cloned()),
        ("dns", dns.cloned()),
        ("server", server.map(String::from)),
    ]
    .into_iter()
    .filter_map(|(name, host)| Some((name, host?)))
    .collect()
}

/// The last two lines, as BusyBox and others write them.
fn parse(text: &str) -> Option<Answers> {
    let counts = text.lines().find(|l| l.contains(" packets transmitted"))?;
    let mut counts = counts
        .split(", ")
        .map(|c| c.split(' ').next()?.parse::<f64>().ok());
    let (sent, received) = (counts.next()??, counts.next()??);
    if sent < 1.0 {
        return None;
    }
    let times = text.lines().find(|l| l.contains("min/avg/max"));
    let times = times.and_then(|l| {
        let mut times = l.split_once(" = ")?.1.split([' ', '/']).skip(1);
        let mut next = || Some(times.next()?.parse::<f64>().ok()? / 1000.0);
        Some((next()?, next()?))
    });
    Some(Answers {
        loss: (1.0 - received / sent).clamp(0.0, 1.0),
        times,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use openwrt_mgmt_proto::v1::Interface;

    #[test]
    fn reads_ping() {
        let busybox = "PING 192.0.2.1 (192.0.2.1): 56 data bytes\n\n--- 192.0.2.1 ping statistics ---\n30 packets transmitted, 27 packets received, 10% packet loss\nround-trip min/avg/max = 1.000/20.000/300.000 ms\n";
        let found = parse(busybox).unwrap();
        assert!((found.loss - 0.1).abs() < 1e-9);
        assert_eq!(found.times, Some((0.02, 0.3)));
        let iputils = "2 packets transmitted, 2 received, 0% packet loss, time 1001ms\nrtt min/avg/max/mdev = 1.000/2.000/3.000/0.500 ms\n";
        let expected = Answers {
            loss: 0.0,
            times: Some((0.002, 0.003)),
        };
        assert_eq!(parse(iputils), Some(expected));
        let lost = parse("30 packets transmitted, 0 packets received, 100% packet loss\n");
        assert_eq!(
            lost,
            Some(Answers {
                loss: 1.0,
                times: None
            })
        );
        assert_eq!(parse("ping: bad address 'x'\n"), None);
    }

    #[test]
    fn asks_each_machine_once() {
        let mut report = Report {
            interfaces: vec![Interface {
                up: true,
                gateways: vec!["fe80::1".into(), "192.0.2.1".into()],
                dns: vec!["192.0.2.1".into(), "192.0.2.53".into()],
                ..Default::default()
            }],
            ..Default::default()
        };
        let found = targets(&report, "example.com");
        assert_eq!(
            (&*found["gateway"], &*found["dns"], &*found["server"]),
            ("192.0.2.1", "192.0.2.53", "example.com")
        );
        assert_eq!(targets(&report, "192.0.2.1").len(), 2);
        report.interfaces.clear();
        assert_eq!(targets(&report, "example.com").len(), 1);
    }
}
