//! What SwOS, the system of small switches from MikroTik, says about itself.
//!
//! Its web page is made from a few files, in a notation of their own: numbers are
//! hexadecimal, texts are too, and ports are bits of a number. Nobody documents them, so
//! the names are those of that page, seen in SwOS 2.20 on a CSS326. Everything may be missing.

use crate::device::clean;
use openwrt_mgmt_proto::portal::{DiffLine, Switch, SwitchClient, SwitchPort, SwitchVlan};
use std::collections::{BTreeMap, HashMap};

/// Those with settings. The others only have what changes all the time.
pub const CONFIG: [&str; 6] = ["sys.b", "link.b", "fwd.b", "vlan.b", "lacp.b", "rstp.b"];
const MAX_PORTS: usize = 64;
const MAX_VLANS: usize = 512;
const MAX_CLIENTS: usize = 2000;
/// Lists of objects with lists is as deep as it gets.
const MAX_DEPTH: usize = 4;

#[derive(PartialEq, Debug)]
enum Value {
    Number(u64),
    /// Still in hexadecimal, as it may be a MAC address.
    Text(String),
    List(Vec<Value>),
    Object(Vec<(String, Value)>),
}

struct Parser<'a>(&'a str);

impl<'a> Parser<'a> {
    fn eat(&mut self, what: char) -> Option<()> {
        self.0 = self.0.strip_prefix(what)?;
        Some(())
    }

    fn take(&mut self, good: impl Fn(char) -> bool) -> &'a str {
        let end = self.0.find(|c| !good(c)).unwrap_or(self.0.len());
        let (word, rest) = self.0.split_at(end);
        self.0 = rest;
        word
    }

    /// Items up to `end`, with commas in between.
    fn items<T>(&mut self, end: char, item: impl Fn(&mut Self) -> Option<T>) -> Option<Vec<T>> {
        let mut items = Vec::new();
        while self.eat(end).is_none() {
            if !items.is_empty() {
                self.eat(',')?;
            }
            items.push(item(self)?);
        }
        Some(items)
    }

    fn value(&mut self, depth: usize) -> Option<Value> {
        let depth = depth.checked_sub(1)?;
        if self.eat('{').is_some() {
            let items = self.items('}', |p| {
                let name = p.take(|c| c.is_ascii_alphanumeric() || c == '_');
                p.eat(':')?;
                Some((name.to_string(), p.value(depth)?))
            })?;
            return Some(Value::Object(items));
        }
        if self.eat('[').is_some() {
            return Some(Value::List(self.items(']', |p| p.value(depth))?));
        }
        if self.eat('\'').is_some() {
            let text = self.take(|c| c.is_ascii_hexdigit()).to_string();
            self.eat('\'')?;
            return Some(Value::Text(text));
        }
        self.0 = self.0.strip_prefix("0x")?;
        let digits = self.take(|c| c.is_ascii_hexdigit());
        Some(Value::Number(u64::from_str_radix(digits, 16).ok()?))
    }
}

fn parse(text: &str) -> Option<Value> {
    let mut parser = Parser(text.trim());
    parser.value(MAX_DEPTH).filter(|_| parser.0.is_empty())
}

impl Value {
    fn get(&self, name: &str) -> Option<&Value> {
        match self {
            Self::Object(items) => items.iter().find(|(n, _)| n == name).map(|(_, v)| v),
            _ => None,
        }
    }

    fn list(&self) -> &[Value] {
        match self {
            Self::List(items) => items,
            _ => &[],
        }
    }

    fn number(&self) -> Option<u64> {
        match self {
            Self::Number(number) => Some(*number),
            _ => None,
        }
    }

    /// Whether the bit is set. With many ports, there are several numbers of 32 bits.
    fn bit(&self, port: usize) -> bool {
        let is_set = |number: u64, bit: usize| bit < 64 && number >> bit & 1 == 1;
        match self {
            Self::Number(number) => is_set(*number, port),
            Self::List(numbers) => (numbers.get(port / 32))
                .and_then(Value::number)
                .is_some_and(|n| is_set(n, port % 32)),
            _ => false,
        }
    }

    fn text(&self) -> Option<String> {
        let Self::Text(digits) = self else {
            return None;
        };
        let bytes: Option<Vec<u8>> = (0..digits.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(digits.get(at..at + 2)?, 16).ok())
            .collect();
        let text = clean(&String::from_utf8_lossy(&bytes?));
        Some(text.trim().to_string())
    }

    fn mac(&self) -> Option<String> {
        let Self::Text(digits) = self else {
            return None;
        };
        let pairs: Vec<&str> = (0..12)
            .step_by(2)
            .filter_map(|at| digits.get(at..at + 2))
            .collect();
        let good = digits.len() == 12 && digits.bytes().any(|b| b != b'0');
        good.then(|| pairs.join(":").to_ascii_lowercase())
    }
}

/// The files of a switch. Those that make no sense are left out.
pub struct Files(HashMap<String, Value>);

impl Files {
    pub fn parse(files: &HashMap<String, String>) -> Self {
        let parsed = files.iter();
        Self(
            parsed
                .filter_map(|(name, text)| Some((name.clone(), parse(text)?)))
                .collect(),
        )
    }

    fn get(&self, file: &str, name: &str) -> Option<&Value> {
        self.0.get(file)?.get(name)
    }

    fn number(&self, file: &str, name: &str) -> Option<u64> {
        self.get(file, name)?.number()
    }

    fn is_on(&self, file: &str, name: &str) -> bool {
        self.number(file, name).is_some_and(|n| n != 0)
    }

    fn text(&self, file: &str, name: &str) -> String {
        let value = self.get(file, name).and_then(Value::text);
        value.unwrap_or_default()
    }

    fn bit(&self, file: &str, name: &str, port: usize) -> bool {
        self.get(file, name).is_some_and(|v| v.bit(port))
    }

    fn item(&self, file: &str, name: &str, port: usize) -> Option<&Value> {
        self.get(file, name)?.list().get(port)
    }

    fn at(&self, file: &str, name: &str, port: usize) -> Option<u64> {
        self.item(file, name, port)?.number()
    }

    /// Empty if this is no switch.
    pub fn mac(&self) -> String {
        let mac = self.get("sys.b", "mac").and_then(Value::mac);
        mac.unwrap_or_default()
    }

    fn ports(&self) -> usize {
        let count = self.number("link.b", "prt").unwrap_or_default();
        usize::try_from(count).unwrap_or(MAX_PORTS).min(MAX_PORTS)
    }

    /// Numbers of the ports whose bit is set, as they are written on the switch.
    fn members(&self, bits: Option<&Value>) -> Vec<u32> {
        let ports = (0..self.ports()).filter(|p| bits.is_some_and(|b| b.bit(*p)));
        ports.map(|p| p as u32 + 1).collect()
    }

    fn vlans(&self) -> Vec<(&Value, SwitchVlan)> {
        let all = self.0.get("vlan.b").map(Value::list).unwrap_or_default();
        (all.iter().take(MAX_VLANS))
            .filter_map(|vlan| {
                let id = u32::try_from(vlan.get("vid")?.number()?).ok()?;
                let name = vlan.get("nm").and_then(Value::text).unwrap_or_default();
                let ports = self.members(vlan.get("mbr"));
                Some((vlan, SwitchVlan { id, name, ports }))
            })
            .collect()
    }

    /// Bytes that came in and went out, and since when they are counted.
    pub fn counters(&self) -> Counters {
        let wide = |low: &str, high: &str, port: usize| {
            let low = self.at("stats.b", low, port)?;
            let high = self.at("stats.b", high, port).unwrap_or_default();
            Some((high & 0xffff_ffff) << 32 | (low & 0xffff_ffff))
        };
        Counters {
            // In hundredths.
            uptime: self.number("sys.b", "upt").unwrap_or_default() as f64 / 100.0,
            bytes: (0..self.ports())
                .map(|p| Some((wide("rb", "rbh", p)?, wide("tb", "tbh", p)?)))
                .collect(),
        }
    }

    /// Broken packets that each port received.
    pub fn errors(&self) -> Vec<Option<f64>> {
        let ports = 0..self.ports();
        ports
            .map(|p| Some(self.at("stats.b", "rfcs", p)? as f64))
            .collect()
    }

    /// In °C, if it tells.
    pub fn temperature(&self) -> Option<i32> {
        // Below zero, it goes around.
        let temperature = self.number("sys.b", "temp")? as u32 as i32;
        Some(temperature).filter(|t| (-50..200).contains(t) && *t != 0)
    }

    /// All but what the server knows better. `names` are those of devices, by MAC address.
    pub fn describe(&self, names: &HashMap<String, String>) -> Switch {
        const SPEEDS: [u32; 7] = [10, 100, 1000, 10000, 5000, 2500, 40000];
        let vlans = self.vlans();
        let mut clients: BTreeMap<u64, Vec<SwitchClient>> = BTreeMap::new();
        let heard = self.0.get("!dhost.b").map(Value::list).unwrap_or_default();
        for client in heard.iter().take(MAX_CLIENTS) {
            let number = |name: &str| client.get(name).and_then(Value::number);
            if let (Some(port), Some(mac)) = (number("prt"), client.get("adr").and_then(Value::mac))
            {
                clients.entry(port).or_default().push(SwitchClient {
                    name: names.get(&mac).cloned().unwrap_or_default(),
                    vlan: number("vid").unwrap_or_default() as u32,
                    mac,
                });
            }
        }
        // Modules only have the last ports, and combined ones are at the end.
        let first_module = self.number("link.b", "sfpo").unwrap_or(u64::MAX);
        let ports = (0..self.ports()).map(|port| {
            let up = self.bit("link.b", "lnk", port);
            let speed = self.at("link.b", "spd", port).filter(|_| up);
            let speed = speed.and_then(|s| SPEEDS.get(usize::try_from(s).ok()?));
            let module = (port as u64).checked_sub(first_module).map(|m| m as usize);
            let module = module.map(|m| {
                let part = |name| self.item("sfp.b", name, m).and_then(Value::text);
                [part("vnd"), part("pnr")].map(Option::unwrap_or_default)
            });
            let number = port as u32 + 1;
            SwitchPort {
                number,
                name: self.port_name(port),
                disabled: !self.bit("link.b", "en", port),
                up,
                speed: speed.copied().unwrap_or_default(),
                default_vlan: self.at("fwd.b", "dvid", port).unwrap_or_default() as u32,
                vlans: (vlans.iter())
                    .filter(|(_, v)| v.ports.contains(&number))
                    .map(|(_, v)| v.id)
                    .collect(),
                errors: self.at("stats.b", "rfcs", port).unwrap_or_default(),
                clients: clients.remove(&(port as u64)).unwrap_or_default(),
                module: module.unwrap_or_default().join(" ").trim().into(),
                ..Default::default()
            }
        });
        Switch {
            name: self.text("sys.b", "id"),
            model: self.text("sys.b", "brd"),
            version: self.text("sys.b", "ver"),
            serial: self.text("sys.b", "sid"),
            mac: self.mac(),
            uptime_secs: self.counters().uptime as u64,
            temperature: self.temperature(),
            ports: ports.collect(),
            vlans: vlans.into_iter().map(|(_, vlan)| vlan).collect(),
            warnings: self.warnings(),
            ..Default::default()
        }
    }

    fn port_name(&self, port: usize) -> String {
        let name = self.item("link.b", "nm", port).and_then(Value::text);
        name.unwrap_or_default()
    }

    fn vlan_mode(&self, port: usize) -> &'static str {
        const MODES: [&str; 4] = ["disabled", "optional", "enabled", "strict"];
        choice(&MODES, self.at("fwd.b", "vlan", port))
    }

    fn warnings(&self) -> Vec<String> {
        let vlans = self.vlans();
        // By VLAN, the ports that put devices into it without being a member.
        let mut lost: BTreeMap<u64, Vec<u32>> = BTreeMap::new();
        for port in 0..self.ports() {
            let Some(vlan) = self.at("fwd.b", "dvid", port).filter(|v| *v != 0) else {
                continue;
            };
            let number = port as u32 + 1;
            let is_member = |v: &SwitchVlan| u64::from(v.id) == vlan && v.ports.contains(&number);
            if self.vlan_mode(port) != "disabled"
                && self.bit("link.b", "en", port)
                && !vlans.iter().any(|(_, v)| is_member(v))
            {
                lost.entry(vlan).or_default().push(number);
            }
        }
        let warning = |(vlan, ports): (u64, Vec<u32>)| {
            let (port, puts, is) = match ports.len() {
                1 => ("Port", "puts", "is not a member"),
                _ => ("Ports", "put", "are not members"),
            };
            format!(
                "{port} {} {puts} devices into VLAN {vlan}, but {is} of it. They may not get \
                 answers, or stop working with a stricter VLAN mode.",
                ranges(&ports)
            )
        };
        lost.into_iter().map(warning).collect()
    }

    /// Its settings in plain words, one line for each port, each VLAN and so on. A line
    /// that is new counts as a change, but only between two that this server has written.
    fn config(&self) -> Vec<String> {
        let mut lines = Vec::new();
        let on = |is_on: bool| if is_on { "on" } else { "off" };
        let sys = |name: &str| self.get("sys.b", name);
        let address = |name: &str| {
            let address = self.number("sys.b", name).unwrap_or_default() as u32;
            // The first number is the last byte.
            std::net::Ipv4Addr::from(address.to_le_bytes())
        };
        lines.push(format!("Name: {}", self.text("sys.b", "id")));
        let own = address("ip");
        lines.push(match self.number("sys.b", "iptp") {
            Some(0) => format!("Address: from DHCP, or else {own}"),
            Some(1) => format!("Address: {own}"),
            Some(2) => "Address: from DHCP".into(),
            _ => "Address: unknown".into(),
        });
        let from = match self.number("sys.b", "allm") {
            Some(size) if size > 0 => format!("{}/{size}", address("alla")),
            _ => "anywhere".into(),
        };
        let vlan = match self.number("sys.b", "avln") {
            Some(vlan) if vlan > 0 => format!("VLAN {vlan}"),
            _ => "any VLAN".into(),
        };
        lines.push(format!(
            "Web page: open to {from}, {vlan}, ports {}",
            ranges(&self.members(sys("allp")))
        ));
        lines.push(format!(
            "RSTP priority: {:04x}",
            self.number("sys.b", "prio").unwrap_or_default()
        ));
        for (name, title) in [
            ("ivl", "Independent VLAN lookup"),
            ("igmp", "IGMP snooping"),
            ("frmc", "Forward reserved multicast"),
        ] {
            lines.push(format!("{title}: {}", on(self.is_on("sys.b", name))));
        }
        for (name, title) in [
            ("dtrp", "Trusted for DHCP"),
            ("pdsc", "Discovery"),
            ("igfl", "IGMP fast leave"),
        ] {
            let ports = ranges(&self.members(sys(name)));
            lines.push(format!("{title}: ports {ports}"));
        }
        let mirror = self.members(self.get("fwd.b", "mrto"));
        let ports = 0..self.ports();
        lines.extend(ports.map(|port| self.port_config(port, &mirror)));
        for (vlan, SwitchVlan { id, name, ports }) in self.vlans() {
            let mut parts = vec![format!("ports {}", ranges(&ports))];
            let is = |name: &str| (vlan.get(name).and_then(Value::number)).is_some_and(|n| n != 0);
            for (name, usual, unusual) in [
                ("piso", true, "without port isolation"),
                ("lrn", true, "without learning"),
                ("mrr", false, "mirrored"),
                ("igmp", false, "IGMP snooping"),
            ] {
                if is(name) != usual {
                    parts.push(unusual.into());
                }
            }
            lines.push(format!("VLAN {}: {}", titled(id, &name), parts.join(", ")));
        }
        lines
    }

    /// Always in the same order, and what is as on a new switch only if it matters.
    fn port_config(&self, port: usize, mirror: &[u32]) -> String {
        const SPEEDS: [&str; 7] = ["10M", "100M", "1G", "10G", "5G", "2.5G", "40G"];
        const RECEIVES: [&str; 3] = ["any", "only tagged", "only untagged"];
        const LAG: [&str; 3] = ["passive", "active", "static"];
        let number = port as u32 + 1;
        let link = |name| self.bit("link.b", name, port);
        let fwd = |name| self.bit("fwd.b", name, port);
        let mut parts = vec![if link("en") { "on" } else { "off" }.to_string()];
        if !link("an") {
            let speed = choice(&SPEEDS, self.at("link.b", "spdc", port));
            let duplex = if link("dpxc") { "full" } else { "half" };
            parts.push(format!("always {speed} {duplex} duplex"));
        }
        parts.push(format!(
            "default VLAN {} ({}, takes {}{})",
            self.at("fwd.b", "dvid", port).unwrap_or_default(),
            self.vlan_mode(port),
            choice(&RECEIVES, self.at("fwd.b", "vlni", port)),
            if fwd("fvid") { ", forced" } else { "" }
        ));
        let flow = (link("fctc"), link("fctr"));
        if flow != (true, false) {
            let way = match flow {
                (true, _) => "both ways",
                (_, true) => "for receiving",
                _ => "off",
            };
            parts.push(format!("flow control {way}"));
        }
        // It never sends anything back to where it came from.
        let reaches = self.members(self.get("fwd.b", &format!("fp{number}")));
        let all = (1..=self.ports() as u32).filter(|p| *p != number);
        let apart: Vec<u32> = all.filter(|p| !reaches.contains(p)).collect();
        if !apart.is_empty() {
            parts.push(format!("does not reach ports {}", ranges(&apart)));
        }
        let mode = self.at("lacp.b", "mode", port).unwrap_or_default();
        if mode != 0 {
            let group = match self.at("lacp.b", "sgrp", port).unwrap_or_default() {
                0 => String::new(),
                group => format!(", group {group}"),
            };
            parts.push(format!("LAG {}{group}", choice(&LAG, Some(mode))));
        }
        if !self.bit("rstp.b", "ena", port) {
            parts.push("without RSTP".into());
        }
        for (name, text) in [("lck", "locked"), ("lckf", "locked to the first device")] {
            if fwd(name) {
                parts.push(text.into());
            }
        }
        for (name, text) in [("imr", "incoming"), ("omr", "outgoing")] {
            if fwd(name) {
                parts.push(format!("{text} mirrored to port {}", ranges(mirror)));
            }
        }
        if let Some(limit) = self.at("fwd.b", "ir", port).filter(|l| *l != 0) {
            parts.push(format!("limited to {limit} bit/s"));
        }
        if let Some(share) = self.at("fwd.b", "srt", port).filter(|s| *s != 100) {
            parts.push(format!("storms up to {share}%"));
        }
        if fwd("suni") {
            parts.push("limits unknown unicast".into());
        }
        if !fwd("fmc") {
            parts.push("no unknown multicast".into());
        }
        let title = titled(number, &self.port_name(port));
        format!("Port {title}: {}", parts.join(", "))
    }
}

fn choice(names: &[&'static str], number: Option<u64>) -> &'static str {
    let found = number.and_then(|n| names.get(usize::try_from(n).ok()?));
    found.copied().unwrap_or("unknown")
}

fn titled(number: u32, name: &str) -> String {
    match name {
        "" => number.to_string(),
        name => format!("{number} ({name})"),
    }
}

/// Such as 2–4, 7. Expects them in order.
pub fn ranges(numbers: &[u32]) -> String {
    let mut found: Vec<(u32, u32)> = Vec::new();
    for number in numbers {
        match found.last_mut() {
            Some((_, last)) if *last + 1 == *number => *last = *number,
            _ => found.push((*number, *number)),
        }
    }
    if found.is_empty() {
        return "none".into();
    }
    let text = |(first, last): &(u32, u32)| match last - first {
        0 => first.to_string(),
        1 => format!("{first}, {last}"),
        _ => format!("{first}–{last}"),
    };
    found.iter().map(text).collect::<Vec<_>>().join(", ")
}

/// What is another setting in `new`. Both are put into words right now, so another version
/// of this server never looks like a change.
pub fn changes(old: &Files, new: &Files) -> Vec<DiffLine> {
    let (old, new) = (old.config(), new.config());
    let line = |added, text: &String| DiffLine {
        added,
        text: text.clone(),
    };
    let gone = old.iter().filter(|l| !new.contains(l));
    let come = new.iter().filter(|l| !old.contains(l));
    let gone = gone.map(|l| line(false, l));
    gone.chain(come.map(|l| line(true, l))).collect()
}

/// How far the counters of each port are.
pub struct Counters {
    uptime: f64,
    bytes: Vec<Option<(u64, u64)>>,
}

impl Counters {
    /// Bytes that each port received and sent.
    pub fn bytes(&self) -> (Vec<Option<f64>>, Vec<Option<f64>>) {
        let both = self.bytes.iter();
        both.map(|b| b.map(|(rx, tx)| (rx as f64, tx as f64)).unzip())
            .unzip()
    }

    /// Bytes per second since `old`, by port. Nothing if it started again since, or someone
    /// reset them.
    pub fn since(&self, old: &Self) -> Vec<Option<(f64, f64)>> {
        let secs = self.uptime - old.uptime;
        let rate = |new: u64, old: u64| Some(new.checked_sub(old)? as f64 / secs);
        (self.bytes.iter())
            .zip(&old.bytes)
            .map(|(new, old)| {
                let ((rx, tx), (old_rx, old_tx)) = (new.as_ref()?, old.as_ref()?);
                let rates = (rate(*rx, *old_rx)?, rate(*tx, *old_tx)?);
                (secs >= 1.0).then_some(rates)
            })
            .collect()
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Read from a real one, with other names and addresses.
    pub fn css326() -> HashMap<String, String> {
        macro_rules! files {
            ($($name:literal),*) => {
                [$(($name, include_str!(concat!("golden/css326/", $name)))),*]
            };
        }
        let files = files![
            "sys.b", "link.b", "sfp.b", "fwd.b", "vlan.b", "lacp.b", "rstp.b", "stats.b",
            "!dhost.b"
        ];
        (files.into_iter())
            .map(|(name, text)| (name.to_string(), text.to_string()))
            .collect()
    }

    /// With something else in a file. Panics if it is not in there.
    pub fn with(file: &str, old: &str, new: &str) -> HashMap<String, String> {
        let mut files = css326();
        let text = files.get_mut(file).unwrap();
        assert!(text.contains(old));
        *text = text.replacen(old, new, 1);
        files
    }

    #[test]
    fn reads_the_notation() {
        let number = Value::Number;
        let object = parse("{a:0x0a,b:'6869',c:[0x01,0x02],d:{}}\n").unwrap();
        assert_eq!(object.get("a"), Some(&number(10)));
        assert_eq!(object.get("b").unwrap().text().unwrap(), "hi");
        assert_eq!(object.get("c").unwrap().list(), [number(1), number(2)]);
        assert_eq!(parse("[]"), Some(Value::List(Vec::new())));
        for wrong in [
            "",
            "{",
            "{a}",
            "{a:}",
            "[0x01",
            "[0x01 0x02]",
            "0x",
            "0x11111111111111111",
            "'zz'",
            "'6869",
            "[] and more",
            "<html>",
            &"[".repeat(100_000),
        ] {
            assert_eq!(parse(wrong), None, "{wrong:.20}");
        }
        // Half a character, and one that is no text.
        assert_eq!(Value::Text("686".into()).text(), None);
        assert_eq!(Value::Text("ff00".into()).text().unwrap(), "\u{fffd}");

        let many = parse("[0x00000001,0x80000000]").unwrap();
        let set: Vec<usize> = (0..200).filter(|p| many.bit(*p)).collect();
        assert_eq!(set, [0, 63]);
        assert_eq!(ranges(&[1, 2, 3, 5, 7, 8]), "1–3, 5, 7, 8");
    }

    #[test]
    fn describes_a_real_switch() {
        let names = HashMap::from([("02:00:00:00:01:01".to_string(), "nas".to_string())]);
        let switch = Files::parse(&css326()).describe(&names);
        assert_eq!(
            (
                &*switch.name,
                &*switch.model,
                &*switch.version,
                &*switch.mac
            ),
            ("switch-1", "CSS326-24G-2S+", "2.20", "02:00:00:00:00:01")
        );
        assert_eq!((switch.uptime_secs, switch.temperature), (293, Some(62)));
        assert_eq!(switch.ports.len(), 26);
        let up: Vec<_> = (switch.ports.iter().filter(|p| p.up))
            .map(|p| (p.number, &*p.name, p.speed, p.default_vlan, p.clients.len()))
            .collect();
        assert_eq!(
            up,
            [
                (2, "Printer", 100, 40, 2),
                (3, "Port3", 1000, 30, 5),
                (25, "SFP1", 10000, 1, 5),
                (26, "SFP2 up", 10000, 1, 6),
            ]
        );
        let last = &switch.ports[25];
        assert_eq!(last.vlans, [1, 20, 30, 40, 50]);
        assert_eq!(last.module, "Mikrotik S+85DLC03D");
        assert!(switch.ports[23].module.is_empty());
        let clients = switch.ports.iter().flat_map(|p| &p.clients);
        assert_eq!(clients.filter(|c| c.name == "nas").count(), 1);
        let vlans: Vec<_> = (switch.vlans.iter())
            .map(|v| (v.id, ranges(&v.ports)))
            .collect();
        assert_eq!(vlans[2], (30, "10–18, 25, 26".to_string()));
        assert_eq!(switch.warnings.len(), 2);
        assert!(switch.warnings[0].starts_with("Ports 11–17 put devices into VLAN 20"));
        assert!(switch.warnings[1].starts_with("Ports 1, 3–9 put devices into VLAN 30"));
    }

    #[test]
    fn says_what_changed() {
        let old = Files::parse(&css326());
        assert!(changes(&old, &Files::parse(&css326())).is_empty());
        // What it does all day is no change.
        for (file, was, now) in [
            ("sys.b", "upt:0x000072a2", "upt:0x000172a2"),
            ("sys.b", "temp:0x0000003e", "temp:0x00000030"),
            ("link.b", "lnk:0x03000006", "lnk:0x00000000"),
            ("rstp.b", "role:[0x03", "role:[0x02"),
        ] {
            let new = Files::parse(&with(file, was, now));
            assert!(changes(&old, &new).is_empty(), "{was}");
        }

        let new = Files::parse(&with("fwd.b", "dvid:[0x001e", "dvid:[0x0014"));
        let lines: Vec<_> = (changes(&old, &new).into_iter())
            .map(|l| (l.added, l.text))
            .collect();
        let port = |vlan| format!("Port 1 (Garden): on, default VLAN {vlan} (enabled, takes any)");
        assert_eq!(lines, [(false, port(30)), (true, port(20))]);
        let new = Files::parse(&with("vlan.b", "mbr:0x03000000", "mbr:0x02000000"));
        let lines = changes(&old, &new);
        assert_eq!(lines[1].text, "VLAN 50: ports 26");
        let new = Files::parse(&with("fwd.b", "fp1:0x03fffffe", "fp1:0x03000000"));
        assert!(
            changes(&old, &new)[1]
                .text
                .contains("does not reach ports 2–24")
        );
    }

    #[test]
    fn counts_traffic() {
        let old = Files::parse(&css326()).counters();
        // A minute later, 6000 bytes more on port 2, and past 32 bits on port 26.
        let mut files = with("sys.b", "upt:0x000072a2", "upt:0x00008a12");
        let stats = files.get_mut("stats.b").unwrap();
        *stats = stats
            .replacen("rb:[0x00000000,0x00001a0d", "rb:[0x00000000,0x0000317d", 1)
            .replacen("0x00000000],tb:", "0x00000001],tb:", 1);
        let rates = Files::parse(&files).counters().since(&old);
        assert_eq!(rates[1], Some((100.0, 0.0)));
        let (received, _) = rates[25].unwrap();
        assert!((received - 2f64.powi(32) / 60.0).abs() < 1.0);
        // After a restart, and with nothing in between.
        let new = Files::parse(&files).counters();
        assert!(old.since(&new).iter().all(Option::is_none));
        assert!(new.since(&new).iter().all(Option::is_none));
    }

    /// Nothing that a router makes up may stop the server.
    #[test]
    fn survives_nonsense() {
        let empty = Files::parse(&HashMap::new());
        assert!(empty.mac().is_empty());
        assert!(empty.describe(&HashMap::new()).ports.is_empty());
        let real = css326();
        let good = Files::parse(&real);
        for name in real.keys() {
            for text in [
                "",
                "[]",
                "{}",
                "{prt:0xffffffffffffffff,sfpo:0x00}",
                "[{}]",
                "0x01",
            ] {
                let mut files = real.clone();
                files.insert(name.clone(), text.into());
                let files = Files::parse(&files);
                files.describe(&HashMap::new());
                files.counters().since(&good.counters());
                changes(&good, &files);
            }
            // Other types than expected.
            let swapped = real[name].replace("0x", "'").replace(',', "',");
            let files = HashMap::from([(name.clone(), swapped)]);
            Files::parse(&files).describe(&HashMap::new());
        }
        let port = "{prt:0x40,sfpo:0x00,nm:[0x01],spd:[0xffffffffffffffff],lnk:[0xffffffff]}";
        let files = HashMap::from([
            ("link.b".to_string(), port.to_string()),
            (
                "!dhost.b".to_string(),
                "[{adr:'',prt:0x01},{prt:'00'}]".into(),
            ),
        ]);
        let files = Files::parse(&files);
        assert_eq!(files.describe(&HashMap::new()).ports.len(), 64);
        changes(&good, &files);
    }
}
