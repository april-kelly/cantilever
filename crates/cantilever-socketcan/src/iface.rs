//! The CAN interfaces of this machine and their settings, as `ip link`
//! reports them.

use serde_json::Value;

/// A CAN network interface.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct CanInterface {
    /// The name `ip link` lists it under, e.g. `can0`.
    pub name: String,
    /// Whether it is a CAN controller with a bitrate and modes to set.
    /// Virtual interfaces (`vcan`, `vxcan`) and those attached from user
    /// space (old `slcan`) are not: they can only be brought up or down.
    pub configurable: bool,
    /// What drives it, e.g. `gs_usb`, `vcan`; empty when `ip` does not say.
    pub driver: String,
    /// Where it is attached, e.g. `usb`.
    pub bus: Option<String>,
    /// Brought up (`ip link set … up`): frames can be received.
    pub up: bool,
    /// State of the controller, e.g. `ERROR-ACTIVE`, `STOPPED`, `BUS-OFF`.
    pub state: Option<String>,
    /// Bitrate in bit/s; `None` when none has been set yet.
    pub bitrate: Option<u32>,
    /// Sample point in thousandths of the bit time.
    pub sample_point: Option<u16>,
    pub listen_only: bool,
    /// CAN FD is switched on.
    pub fd: bool,
    /// Bitrate of the data phase of CAN FD frames.
    pub data_bitrate: Option<u32>,
    /// The control modes the controller can be put in (`LISTEN-ONLY`, `FD`,
    /// …), when the kernel says; `None` when it does not.
    pub modes: Option<Vec<String>>,
    /// The only bitrates the controller offers, for those with a fixed set.
    pub bitrates: Vec<u32>,
    /// The same for the data phase.
    pub data_bitrates: Vec<u32>,
    /// The controller has timing for a data phase, so it can do CAN FD.
    fd_timing: bool,
}

/// A bitrate the way people say it: `250 kbit/s`, `1 Mbit/s`, `83.333 kbit/s`.
pub fn fmt_bitrate(bps: u32) -> String {
    let (value, unit) = if bps >= 1_000_000 { (bps as f64 / 1e6, "Mbit/s") } else { (bps as f64 / 1e3, "kbit/s") };
    let text = format!("{value:.3}");
    format!("{} {unit}", text.trim_end_matches('0').trim_end_matches('.'))
}

/// A sample point in thousandths as a fraction of the bit time, which is
/// how `ip` takes it: `0.875`, `0.8`.
pub fn fmt_sample_point(permille: u16) -> String {
    let text = format!("{}.{:03}", permille / 1000, permille % 1000);
    text.trim_end_matches('0').trim_end_matches('.').to_string()
}

impl CanInterface {
    /// Whether the controller can be put in control mode `mode`, when known.
    pub fn supports(&self, mode: &str) -> Option<bool> {
        self.modes.as_ref().map(|modes| modes.iter().any(|m| m == mode))
    }

    /// Whether the controller can do CAN FD, when known.
    pub fn supports_fd(&self) -> Option<bool> {
        if self.fd || self.fd_timing || !self.data_bitrates.is_empty() {
            return Some(true);
        }
        self.supports("FD")
    }

    /// The controller has stopped taking part in the bus after too many
    /// errors, and stays that way until it is restarted.
    pub fn is_bus_off(&self) -> bool {
        self.state.as_deref() == Some("BUS-OFF")
    }

    /// One line on what the interface is and how it is set, for people.
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if !self.driver.is_empty() {
            parts.push(self.driver.clone());
        }
        parts.push(if self.up { "up" } else { "down" }.to_string());
        if !self.configurable {
            parts.push("nothing to set".to_string());
            return parts.join(" · ");
        }
        if self.is_bus_off() {
            parts.push("bus-off".to_string());
        }
        match self.bitrate {
            Some(bitrate) => parts.push(fmt_bitrate(bitrate)),
            None => parts.push("no bitrate set yet".to_string()),
        }
        if let Some(point) = self.sample_point.filter(|_| self.bitrate.is_some()) {
            parts.push(format!("sample point {}", fmt_sample_point(point)));
        }
        if self.fd {
            parts.push(match self.data_bitrate {
                Some(data) => format!("CAN FD, data {}", fmt_bitrate(data)),
                None => "CAN FD".to_string(),
            });
        }
        if self.listen_only {
            parts.push("listen-only".to_string());
        }
        parts.join(" · ")
    }
}

fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key)?.as_str().map(str::to_string)
}

/// A number, also when it is written as text (as `ip` does with fractions).
fn number(value: &Value, key: &str) -> Option<f64> {
    match value.get(key)? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn names(value: &Value, key: &str) -> Option<Vec<String>> {
    Some(value.get(key)?.as_array()?.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
}

fn rates(value: &Value, key: &str) -> Vec<u32> {
    let list = value.get(key).and_then(Value::as_array);
    list.into_iter().flatten().filter_map(|v| v.as_u64()).filter_map(|v| u32::try_from(v).ok()).collect()
}

/// A bitrate in force: from the bit timing, or for controllers with a fixed
/// set of bitrates from the figure `ip` prints beside the set.
fn bitrate(data: &Value, timing: &str, fixed: &str) -> Option<u32> {
    let rate = data.get(timing).and_then(|t| number(t, "bitrate")).or_else(|| number(data, fixed))?;
    (rate >= 1.0 && rate <= u32::MAX as f64).then_some(rate as u32)
}

/// The CAN interfaces in the output of `ip -details -json link show`.
///
/// Whatever `ip` leaves out is taken as not set or not known; other kinds of
/// links are skipped.
pub fn parse(json: &str) -> Result<Vec<CanInterface>, String> {
    let parsed: Value = serde_json::from_str(json).map_err(|e| format!("`ip` gave output that is not JSON: {e}"))?;
    let links = parsed.as_array().ok_or("`ip` gave output that is not a list of links")?;
    let none = Value::Null;
    let mut out = Vec::new();
    for link in links.iter().filter(|l| l.get("link_type").and_then(Value::as_str) == Some("can")) {
        let Some(name) = text(link, "ifname") else { continue };
        let info = link.get("linkinfo").unwrap_or(&none);
        let kind = text(info, "info_kind").unwrap_or_default();
        let data = info.get("info_data").unwrap_or(&none);
        let flags = names(link, "flags").unwrap_or_default();
        let modes_on = names(data, "ctrlmode").unwrap_or_default();
        let timing = data.get("bittiming").unwrap_or(&none);
        let driver = data.get("bittiming_const").and_then(|c| text(c, "name")).unwrap_or_else(|| kind.clone());
        out.push(CanInterface {
            name,
            configurable: kind == "can",
            driver,
            bus: text(link, "parentbus"),
            up: flags.iter().any(|f| f == "UP"),
            state: text(data, "state"),
            bitrate: bitrate(data, "bittiming", "bittiming_bitrate"),
            sample_point: number(timing, "sample_point")
                .filter(|p| (0.0..1.0).contains(p))
                .map(|p| (p * 1000.0).round() as u16),
            listen_only: modes_on.iter().any(|m| m == "LISTEN-ONLY"),
            fd: modes_on.iter().any(|m| m == "FD"),
            data_bitrate: bitrate(data, "data_bittiming", "data_bittiming_bitrate"),
            modes: names(data, "ctrlmode_supported"),
            bitrates: rates(data, "bitrate_const"),
            data_bitrates: rates(data, "data_bitrate_const"),
            fd_timing: data.get("data_bittiming_const").is_some(),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What `ip -details -json link show` prints on a machine with a few adapters.
    pub(crate) const LINKS: &str = include_str!("../tests/data/links.json");

    fn by_name<'a>(all: &'a [CanInterface], name: &str) -> &'a CanInterface {
        all.iter().find(|i| i.name == name).unwrap_or_else(|| panic!("no {name}"))
    }

    #[test]
    fn can_interfaces_are_found_with_their_settings() {
        let all = parse(LINKS).unwrap();
        let listed: Vec<&str> = all.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(listed, vec!["can0", "can1", "can2", "can3", "vcan0", "vxcan1", "slcan0"], "only CAN links");

        // A USB adapter that was set up before and is down.
        let can0 = by_name(&all, "can0");
        assert!(can0.configurable && !can0.up && can0.listen_only && !can0.fd);
        assert_eq!((can0.driver.as_str(), can0.bus.as_deref()), ("gs_usb", Some("usb")));
        assert_eq!((can0.bitrate, can0.sample_point, can0.data_bitrate), (Some(250_000), Some(875), None));
        assert_eq!(can0.state.as_deref(), Some("STOPPED"));
        assert_eq!(
            (can0.supports("LISTEN-ONLY"), can0.supports("FD"), can0.supports_fd()),
            (Some(true), Some(false), Some(false))
        );
        assert_eq!(can0.summary(), "gs_usb · down · 250 kbit/s · sample point 0.875 · listen-only");

        // A CAN FD controller that is up.
        let can1 = by_name(&all, "can1");
        assert!(can1.up && can1.fd && !can1.listen_only);
        assert_eq!((can1.bitrate, can1.sample_point, can1.data_bitrate), (Some(500_000), Some(800), Some(2_000_000)));
        assert_eq!(can1.supports_fd(), Some(true));
        assert_eq!(can1.summary(), "mcp251xfd · up · 500 kbit/s · sample point 0.8 · CAN FD, data 2 Mbit/s");

        // Never set up: no bitrate, and an older kernel that does not list the modes.
        let can2 = by_name(&all, "can2");
        assert_eq!((can2.bitrate, can2.sample_point, &can2.modes), (None, None, &None));
        assert_eq!((can2.supports("LISTEN-ONLY"), can2.supports_fd()), (None, None));
        assert_eq!(can2.summary(), "peak_usb · down · no bitrate set yet");

        // A controller with a fixed set of bitrates, which went bus-off.
        let can3 = by_name(&all, "can3");
        assert_eq!(can3.bitrate, Some(125_000));
        assert_eq!(can3.bitrates.len(), 8);
        assert!(can3.is_bus_off() && can3.up);
        assert_eq!(can3.summary(), "can · up · bus-off · 125 kbit/s");

        // Virtual and user-space interfaces have nothing to set.
        for (name, up, driver) in [("vcan0", true, "vcan"), ("vxcan1", false, "vxcan"), ("slcan0", true, "")] {
            let i = by_name(&all, name);
            assert_eq!((i.configurable, i.up, i.driver.as_str(), i.bitrate), (false, up, driver, None), "{name}");
        }
        assert_eq!(by_name(&all, "vcan0").summary(), "vcan · up · nothing to set");
        assert_eq!(by_name(&all, "slcan0").summary(), "up · nothing to set");
    }

    #[test]
    fn odd_output_is_survived() {
        assert_eq!(parse("[]").unwrap(), Vec::new());
        assert!(parse("").unwrap_err().contains("not JSON"));
        assert!(parse("{\"ifname\":\"can0\"}").unwrap_err().contains("not a list"));
        // Fields of the wrong shape, missing fields and numbers written either way.
        let odd = r#"[
            {"link_type":"can"},
            {"ifname":"can7","link_type":"can","flags":"UP","linkinfo":{"info_kind":"can","info_data":{
                "ctrlmode":"FD","state":7,"bittiming":{"bitrate":"500000","sample_point":0.8},
                "bittiming_bitrate":125000,"bitrate_const":[1,"x",99999999999],"data_bittiming":{"bitrate":0}}}},
            {"ifname":"can8","link_type":"can","linkinfo":7},
            7
        ]"#;
        let all = parse(odd).unwrap();
        assert_eq!(all.len(), 2);
        let can7 = &all[0];
        assert_eq!((can7.name.as_str(), can7.up, can7.fd, &can7.state), ("can7", false, false, &None));
        assert_eq!((can7.bitrate, can7.sample_point, can7.data_bitrate), (Some(500_000), Some(800), None));
        assert_eq!(can7.bitrates, vec![1]);
        assert_eq!(all[1], CanInterface { name: "can8".into(), ..Default::default() });
    }

    #[test]
    fn figures_are_worded() {
        for (bps, text) in [
            (250_000, "250 kbit/s"),
            (1_000_000, "1 Mbit/s"),
            (83_333, "83.333 kbit/s"),
            (2_500_000, "2.5 Mbit/s"),
            (800, "0.8 kbit/s"),
        ] {
            assert_eq!(fmt_bitrate(bps), text);
        }
        assert_eq!([875, 800, 50, 0].map(fmt_sample_point), ["0.875", "0.8", "0.05", "0"]);
    }
}
