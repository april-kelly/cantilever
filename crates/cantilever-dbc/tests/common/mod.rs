//! Shared fixtures for the DBC integration tests.
#![allow(dead_code)]

use std::collections::BTreeMap;

use cantilever_core::frame::MessageKey;
use cantilever_core::project::{
    BitSpan, ByteOrder, Colour, Confidence, MessageAnnotation, Multiplex, NodeDef, Project, Protocol, SignalAnnotation,
    TagDef,
};
use cantilever_dbc::Observed;

pub const BRAKE: MessageKey = MessageKey::standard(0x1A0);
pub const ENGINE: MessageKey = MessageKey::standard(0x0C9);
pub const SPEED: MessageKey = MessageKey::extended(0x18FEF100);
pub const FD: MessageKey = MessageKey::standard(0x123).with_fd(true);
pub const TAGGED_ONLY: MessageKey = MessageKey::standard(0x3E8);
pub const STUB: MessageKey = MessageKey::standard(0x555);

/// A project exercising every construct the exporter knows.
pub fn sample_project() -> Project {
    let mut p = Project::new();
    p.protocol = Protocol::J1939;
    p.dbc_settings.include_guesses = true;
    p.tags = vec![
        TagDef { name: "brake".into(), colour: Colour::Red, description: None },
        TagDef { name: "engine".into(), colour: Colour::Green, description: None },
        TagDef { name: "todo".into(), colour: Colour::Yellow, description: None },
    ];
    p.nodes = vec![
        NodeDef {
            name: "ABS".into(),
            address: Some(0x0B),
            j1939_name: Some(0x8012_0304_0560_0789 & !(1 << 48)),
            description: Some("Brake controller".into()),
        },
        NodeDef { name: "ECM".into(), address: Some(0x00), j1939_name: None, description: None },
        NodeDef { name: "Dash".into(), ..Default::default() },
    ];

    // Classic 11-bit message with Intel and Motorola signals, notes, value table.
    let mut brake = MessageAnnotation {
        name: Some("BrakeStatus".into()),
        description: Some("Changes when the pedal is pressed.\nByte 3 \"unknown\".".into()),
        transmitter: Some("ABS".into()),
        confidence: Confidence::Likely,
        dlc: Some(8),
        ..Default::default()
    };
    brake.tags.insert("brake".into());
    brake.byte_notes.insert(BitSpan::byte(3), "looks like a rolling counter".into());
    brake.byte_notes.insert(BitSpan::bits(44, 47), "status nibble?".into());
    let mut pedal = SignalAnnotation::new("PedalPos", 8, 8, ByteOrder::Intel);
    pedal.factor = 0.4;
    pedal.min = Some(0.0);
    pedal.max = Some(100.0);
    pedal.unit = Some("%".into());
    pedal.confidence = Confidence::Guess;
    pedal.description = Some("Pedal travel".into());
    pedal.receivers = vec!["ECM".into(), "Dash".into()];
    pedal.tags.insert("todo".into());
    brake.signals.push(pedal);
    let mut pressure = SignalAnnotation::new("Pressure", 24, 12, ByteOrder::Motorola);
    pressure.factor = 0.25;
    pressure.offset = -10.0;
    pressure.unit = Some("bar".into());
    brake.signals.push(pressure);
    let mut state = SignalAnnotation::new("State", 0, 2, ByteOrder::Intel);
    state.value_table = [(0, "Off".to_string()), (1, "On".to_string()), (3, "Fault".to_string())].into();
    state.confidence = Confidence::Confirmed;
    brake.signals.push(state);
    let mut temp = SignalAnnotation::new("Temp", 32, 8, ByteOrder::Intel);
    temp.signed = true;
    temp.offset = -40.0;
    temp.min = Some(-40.0);
    temp.max = Some(215.0);
    temp.unit = Some("°C".into());
    brake.signals.push(temp);
    p.messages.insert(BRAKE, brake);

    // Multiplexed message.
    let mut engine = MessageAnnotation {
        name: Some("EngineData".into()),
        transmitter: Some("ECM".into()),
        dlc: Some(8),
        ..Default::default()
    };
    engine.tags.insert("engine".into());
    let mut mode = SignalAnnotation::new("Mode", 0, 4, ByteOrder::Intel);
    mode.multiplex = Some(Multiplex::Multiplexor);
    let mut rpm = SignalAnnotation::new("Rpm", 16, 16, ByteOrder::Motorola);
    rpm.multiplex = Some(Multiplex::Multiplexed(0));
    rpm.factor = 0.125;
    rpm.unit = Some("rpm".into());
    let mut torque = SignalAnnotation::new("Torque", 8, 16, ByteOrder::Intel);
    torque.multiplex = Some(Multiplex::Multiplexed(1));
    torque.signed = true;
    engine.signals = vec![mode, rpm, torque];
    p.messages.insert(ENGINE, engine);

    // J1939 29-bit message with an SPN.
    let mut speed = MessageAnnotation {
        name: Some("CCVS".into()),
        description: Some("Cruise control / vehicle speed".into()),
        dlc: Some(8),
        confidence: Confidence::Confirmed,
        ..Default::default()
    };
    let mut wheel = SignalAnnotation::new("WheelBasedSpeed", 8, 16, ByteOrder::Intel);
    wheel.factor = 0.00390625;
    wheel.min = Some(0.0);
    wheel.max = Some(250.996);
    wheel.unit = Some("km/h".into());
    wheel.spn = Some(84);
    speed.signals.push(wheel);
    p.messages.insert(SPEED, speed);

    // CAN FD message with a signal deep in the payload.
    let mut fd = MessageAnnotation { name: Some("FdBlob".into()), dlc: Some(64), ..Default::default() };
    fd.signals.push(SignalAnnotation::new("Tail", 63 * 8, 8, ByteOrder::Intel));
    fd.signals.push(SignalAnnotation::new("Wide", 15 * 8, 64, ByteOrder::Motorola));
    // IEEE 754 signals: a single in bytes 16-19, a big-endian double in bytes 24-31.
    let mut volts = SignalAnnotation::new("Volts", 16 * 8, 32, ByteOrder::Intel);
    volts.float = true;
    volts.factor = 0.001;
    volts.unit = Some("V".into());
    fd.signals.push(volts);
    let mut energy = SignalAnnotation::new("Energy", 31 * 8, 64, ByteOrder::Motorola);
    energy.float = true;
    fd.signals.push(energy);
    p.messages.insert(FD, fd);

    // Only tagged: exported under an automatic name.
    let mut tagged = MessageAnnotation { dlc: Some(2), ..Default::default() };
    tagged.tags.insert("todo".into());
    p.messages.insert(TAGGED_ONLY, tagged);
    p
}

pub fn observed() -> BTreeMap<MessageKey, Observed> {
    [
        (BRAKE, Observed { len: 8, cycle_time_ms: Some(20) }),
        (ENGINE, Observed { len: 8, cycle_time_ms: Some(10) }),
        (SPEED, Observed { len: 8, cycle_time_ms: Some(100) }),
        (STUB, Observed { len: 3, cycle_time_ms: Some(1000) }),
    ]
    .into()
}
