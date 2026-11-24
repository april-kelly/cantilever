//! From the settings a capture wants to the `ip` commands that bring an
//! interface there.

use std::fmt;

use crate::iface::{CanInterface, fmt_bitrate, fmt_sample_point};

/// How a CAN controller should be set for a capture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    /// Bitrate in bit/s.
    pub bitrate: u32,
    /// Sample point in thousandths of the bit time; `None` leaves the choice
    /// to the driver (and an interface that has one as it is).
    pub sample_point: Option<u16>,
    /// Never transmit, not even the acknowledgement of a frame.
    pub listen_only: bool,
    /// CAN FD with this bitrate for the data phase; `None` for classic CAN.
    pub data_bitrate: Option<u32>,
}

impl Settings {
    /// The settings `iface` has now: what a dialog shows before anything is
    /// changed. `None` for an interface that has nothing to set, or no
    /// bitrate yet.
    pub fn of(iface: &CanInterface) -> Option<Settings> {
        if !iface.configurable {
            return None;
        }
        Some(Settings {
            bitrate: iface.bitrate?,
            sample_point: iface.sample_point,
            listen_only: iface.listen_only,
            data_bitrate: iface.data_bitrate.filter(|_| iface.fd),
        })
    }
}

/// One invocation of `ip`: its arguments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step(pub Vec<String>);

impl Step {
    fn new(args: &[&str]) -> Step {
        Step(args.iter().map(|a| a.to_string()).collect())
    }
}

impl fmt::Display for Step {
    /// The command as one would type it: `ip link set can0 up`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ip {}", self.0.join(" "))
    }
}

fn offered(rates: &[u32]) -> String {
    rates.iter().map(|r| fmt_bitrate(*r).replace(" kbit/s", "k").replace(" Mbit/s", "M")).collect::<Vec<_>>().join(", ")
}

/// One of the things [`Settings`] say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Setting {
    Bitrate,
    ListenOnly,
    Fd,
    DataBitrate,
}

/// Whether `iface` can be set the way `want` asks, as far as that can be
/// told without trying. The error says which setting cannot be had, and why.
pub fn check(iface: &CanInterface, want: &Settings) -> Result<(), (Setting, String)> {
    let name = &iface.name;
    if !iface.bitrates.is_empty() && !iface.bitrates.contains(&want.bitrate) {
        return Err((Setting::Bitrate, format!("{name} only offers these bitrates: {}", offered(&iface.bitrates))));
    }
    if want.listen_only && iface.supports("LISTEN-ONLY") == Some(false) {
        let why = format!("{name} cannot listen only: its controller always takes part in the bus");
        return Err((Setting::ListenOnly, why));
    }
    if let Some(data) = want.data_bitrate {
        if iface.supports_fd() == Some(false) {
            return Err((Setting::Fd, format!("{name} cannot do CAN FD")));
        }
        if data < want.bitrate {
            return Err((Setting::DataBitrate, "the data bitrate of CAN FD is at least the bitrate".into()));
        }
        if !iface.data_bitrates.is_empty() && !iface.data_bitrates.contains(&data) {
            let why = format!("{name} only offers these data bitrates: {}", offered(&iface.data_bitrates));
            return Err((Setting::DataBitrate, why));
        }
    }
    Ok(())
}

/// The commands that take `iface` from how it is to up and set as `want`
/// asks, in order. There are none when it already is; `want` is `None` for
/// an interface that has nothing to set.
///
/// Only what differs is touched: settings can only be changed while an
/// interface is down, and taking one down interrupts whoever else uses it.
pub fn plan(iface: &CanInterface, want: Option<&Settings>) -> Vec<Step> {
    let name = iface.name.as_str();
    let down = Step::new(&["link", "set", name, "down"]);
    let up = Step::new(&["link", "set", name, "up"]);
    let mut set: Vec<String> = Vec::new();
    if let Some(want) = want.filter(|_| iface.configurable) {
        // A sample point is set together with the bitrate it belongs to.
        let point_differs = want.sample_point.is_some_and(|p| Some(p) != iface.sample_point);
        if iface.bitrate != Some(want.bitrate) || point_differs {
            set.extend(["bitrate".to_string(), want.bitrate.to_string()]);
            if let Some(point) = want.sample_point {
                set.extend(["sample-point".to_string(), fmt_sample_point(point)]);
            }
        }
        match want.data_bitrate {
            Some(data) if !iface.fd || iface.data_bitrate != Some(data) => {
                set.extend(["dbitrate".to_string(), data.to_string(), "fd".to_string(), "on".to_string()]);
            }
            None if iface.fd => set.extend(["fd".to_string(), "off".to_string()]),
            _ => {}
        }
        if want.listen_only != iface.listen_only {
            set.extend(["listen-only".to_string(), if want.listen_only { "on" } else { "off" }.to_string()]);
        }
    }
    let mut steps = Vec::new();
    if !set.is_empty() {
        if iface.up {
            steps.push(down);
        }
        let mut args: Vec<String> = ["link", "set", name, "type", "can"].map(String::from).to_vec();
        args.extend(set);
        steps.push(Step(args));
        steps.push(up);
    } else if !iface.up {
        steps.push(up);
    } else if iface.is_bus_off() {
        // Down and up again is what restarts a controller that gave up.
        steps.extend([down, up]);
    }
    steps
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::iface::parse;

    const LINKS: &str = include_str!("../tests/data/links.json");

    fn iface(name: &str) -> CanInterface {
        parse(LINKS).unwrap().into_iter().find(|i| i.name == name).unwrap()
    }

    fn commands(iface: &CanInterface, want: Option<&Settings>) -> Vec<String> {
        plan(iface, want).iter().map(Step::to_string).collect()
    }

    #[test]
    fn current_settings_are_read_back() {
        assert_eq!(
            Settings::of(&iface("can0")),
            Some(Settings { bitrate: 250_000, sample_point: Some(875), listen_only: true, data_bitrate: None })
        );
        assert_eq!(
            Settings::of(&iface("can1")),
            Some(Settings {
                bitrate: 500_000,
                sample_point: Some(800),
                listen_only: false,
                data_bitrate: Some(2_000_000)
            })
        );
        // Nothing set yet, and nothing to set.
        assert_eq!(Settings::of(&iface("can2")), None);
        assert_eq!(Settings::of(&iface("vcan0")), None);
    }

    #[test]
    fn nothing_is_touched_that_is_already_right() {
        // Up and as wanted: nothing to do, and so nothing that needs root.
        let can1 = iface("can1");
        assert_eq!(commands(&can1, Settings::of(&can1).as_ref()), Vec::<String>::new());
        assert_eq!(commands(&iface("vcan0"), None), Vec::<String>::new());
        // Down but set as wanted: only brought up.
        let can0 = iface("can0");
        assert_eq!(commands(&can0, Settings::of(&can0).as_ref()), vec!["ip link set can0 up"]);
        assert_eq!(commands(&iface("vxcan1"), None), vec!["ip link set vxcan1 up"]);
        // Leaving the sample point to the driver keeps the one there is.
        let auto = Settings { sample_point: None, ..Settings::of(&can0).unwrap() };
        assert_eq!(commands(&can0, Some(&auto)), vec!["ip link set can0 up"]);
        // Settings mean nothing for an interface without any.
        assert_eq!(commands(&iface("slcan0"), Some(&auto)), Vec::<String>::new());
    }

    #[test]
    fn only_what_differs_is_set() {
        let can0 = iface("can0");
        let now = Settings::of(&can0).unwrap();
        let cases = [
            (Settings { bitrate: 500_000, ..now.clone() }, "bitrate 500000 sample-point 0.875"),
            (Settings { bitrate: 500_000, sample_point: None, ..now.clone() }, "bitrate 500000"),
            (Settings { sample_point: Some(800), ..now.clone() }, "bitrate 250000 sample-point 0.8"),
            (Settings { listen_only: false, ..now.clone() }, "listen-only off"),
            (
                Settings { bitrate: 1_000_000, sample_point: Some(750), listen_only: false, data_bitrate: None },
                "bitrate 1000000 sample-point 0.75 listen-only off",
            ),
        ];
        for (want, set) in cases {
            // The interface is down: set, then up.
            assert_eq!(
                commands(&can0, Some(&want)),
                vec![format!("ip link set can0 type can {set}"), "ip link set can0 up".to_string()]
            );
        }
        // One that is up is taken down first.
        let can1 = iface("can1");
        let now = Settings::of(&can1).unwrap();
        let classic = Settings { data_bitrate: None, listen_only: true, ..now.clone() };
        assert_eq!(
            commands(&can1, Some(&classic)),
            vec!["ip link set can1 down", "ip link set can1 type can fd off listen-only on", "ip link set can1 up"]
        );
        let faster = Settings { data_bitrate: Some(4_000_000), ..now };
        assert_eq!(
            commands(&can1, Some(&faster)),
            vec!["ip link set can1 down", "ip link set can1 type can dbitrate 4000000 fd on", "ip link set can1 up"]
        );
        // The first set-up of an interface, with CAN FD.
        let fresh = Settings { bitrate: 500_000, sample_point: None, listen_only: true, data_bitrate: Some(2_000_000) };
        assert_eq!(
            commands(&iface("can2"), Some(&fresh)),
            vec![
                "ip link set can2 type can bitrate 500000 dbitrate 2000000 fd on listen-only on",
                "ip link set can2 up"
            ]
        );
    }

    #[test]
    fn a_controller_that_went_bus_off_is_restarted() {
        let can3 = iface("can3");
        let same = Settings { bitrate: 125_000, sample_point: None, listen_only: false, data_bitrate: None };
        assert_eq!(commands(&can3, Some(&same)), vec!["ip link set can3 down", "ip link set can3 up"]);
        // Setting it anew restarts it anyway.
        let other = Settings { bitrate: 250_000, ..same };
        assert_eq!(
            commands(&can3, Some(&other)),
            vec!["ip link set can3 down", "ip link set can3 type can bitrate 250000", "ip link set can3 up"]
        );
    }

    #[test]
    fn what_an_interface_cannot_do_is_said_before_trying() {
        let want =
            |bitrate, listen_only, data_bitrate| Settings { bitrate, sample_point: None, listen_only, data_bitrate };
        assert_eq!(check(&iface("can0"), &want(250_000, true, None)), Ok(()));
        assert_eq!(
            check(&iface("can0"), &want(250_000, true, Some(2_000_000))),
            Err((Setting::Fd, "can0 cannot do CAN FD".to_string()))
        );
        assert_eq!(check(&iface("can1"), &want(500_000, true, Some(2_000_000))), Ok(()));
        let (which, why) = check(&iface("can1"), &want(500_000, false, Some(250_000))).unwrap_err();
        assert!(which == Setting::DataBitrate && why.contains("at least the bitrate"), "{why}");
        // Where the kernel does not say what the controller can do, trying is how to find out.
        assert_eq!(check(&iface("can2"), &want(33_333, true, Some(2_000_000))), Ok(()));
        assert_eq!(
            check(&iface("can3"), &want(33_333, false, None)),
            Err((
                Setting::Bitrate,
                "can3 only offers these bitrates: 20k, 50k, 100k, 125k, 250k, 500k, 800k, 1M".into()
            ))
        );
        let mut picky = iface("can1");
        picky.data_bitrates = vec![1_000_000, 2_000_000];
        assert_eq!(
            check(&picky, &want(500_000, false, Some(4_000_000))),
            Err((Setting::DataBitrate, "can1 only offers these data bitrates: 1M, 2M".into()))
        );
        assert_eq!(check(&iface("can3"), &want(800_000, false, None)), Ok(()));
        let mut deaf = iface("can0");
        deaf.modes = Some(vec!["LOOPBACK".into()]);
        let (which, why) = check(&deaf, &want(250_000, true, None)).unwrap_err();
        assert!(which == Setting::ListenOnly && why.contains("cannot listen only"), "{why}");
        assert_eq!(check(&deaf, &want(250_000, false, None)), Ok(()));
    }
}
