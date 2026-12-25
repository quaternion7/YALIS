use yalis_core::Input;

// Interoperability identifiers: USB HID keyboard usages and Linux input keycodes.
// They describe physical positions, never characters or the active XKB layout.
// HID 0x31/0x32 both map to Linux KEY_BACKSLASH; capture retains MSC_SCAN when
// available and otherwise uses the canonical 0x31 identity.
const KEYBOARD: &[(u16, u16)] = &[
    (0x04, 30),
    (0x05, 48),
    (0x06, 46),
    (0x07, 32),
    (0x08, 18),
    (0x09, 33),
    (0x0a, 34),
    (0x0b, 35),
    (0x0c, 23),
    (0x0d, 36),
    (0x0e, 37),
    (0x0f, 38),
    (0x10, 50),
    (0x11, 49),
    (0x12, 24),
    (0x13, 25),
    (0x14, 16),
    (0x15, 19),
    (0x16, 31),
    (0x17, 20),
    (0x18, 22),
    (0x19, 47),
    (0x1a, 17),
    (0x1b, 45),
    (0x1c, 21),
    (0x1d, 44),
    (0x1e, 2),
    (0x1f, 3),
    (0x20, 4),
    (0x21, 5),
    (0x22, 6),
    (0x23, 7),
    (0x24, 8),
    (0x25, 9),
    (0x26, 10),
    (0x27, 11),
    (0x28, 28),
    (0x29, 1),
    (0x2a, 14),
    (0x2b, 15),
    (0x2c, 57),
    (0x2d, 12),
    (0x2e, 13),
    (0x2f, 26),
    (0x30, 27),
    (0x31, 43),
    (0x32, 43),
    (0x33, 39),
    (0x34, 40),
    (0x35, 41),
    (0x36, 51),
    (0x37, 52),
    (0x38, 53),
    (0x39, 58),
    (0x3a, 59),
    (0x3b, 60),
    (0x3c, 61),
    (0x3d, 62),
    (0x3e, 63),
    (0x3f, 64),
    (0x40, 65),
    (0x41, 66),
    (0x42, 67),
    (0x43, 68),
    (0x44, 87),
    (0x45, 88),
    (0x46, 99),
    (0x47, 70),
    (0x48, 119),
    (0x49, 110),
    (0x4a, 102),
    (0x4b, 104),
    (0x4c, 111),
    (0x4d, 107),
    (0x4e, 109),
    (0x4f, 106),
    (0x50, 105),
    (0x51, 108),
    (0x52, 103),
    (0x53, 69),
    (0x54, 98),
    (0x55, 55),
    (0x56, 74),
    (0x57, 78),
    (0x58, 96),
    (0x59, 79),
    (0x5a, 80),
    (0x5b, 81),
    (0x5c, 75),
    (0x5d, 76),
    (0x5e, 77),
    (0x5f, 71),
    (0x60, 72),
    (0x61, 73),
    (0x62, 82),
    (0x63, 83),
    (0x64, 86),
    (0x65, 127),
    (0x66, 116),
    (0x67, 117),
    (0x68, 183),
    (0x69, 184),
    (0x6a, 185),
    (0x6b, 186),
    (0x6c, 187),
    (0x6d, 188),
    (0x6e, 189),
    (0x6f, 190),
    (0x70, 191),
    (0x71, 192),
    (0x72, 193),
    (0x73, 194),
    (0x74, 134),
    (0x75, 138),
    (0x76, 130),
    (0x77, 132),
    (0x78, 128),
    (0x79, 129),
    (0x7a, 131),
    (0x7b, 137),
    (0x7c, 133),
    (0x7d, 135),
    (0x7e, 136),
    (0x7f, 113),
    (0x80, 115),
    (0x81, 114),
    (0x85, 121),
    (0x87, 89),
    (0x88, 93),
    (0x89, 124),
    (0x8a, 92),
    (0x8b, 94),
    (0x8c, 95),
    (0x90, 122),
    (0x91, 123),
    (0x92, 90),
    (0x93, 91),
    (0x94, 85),
    (0xe0, 29),
    (0xe1, 42),
    (0xe2, 56),
    (0xe3, 125),
    (0xe4, 97),
    (0xe5, 54),
    (0xe6, 100),
    (0xe7, 126),
];

const CONSUMER: &[(u16, u16)] = &[
    (0xb5, 163),
    (0xb6, 165),
    (0xb7, 166),
    (0xcd, 164),
    (0xe2, 113),
    (0xe9, 115),
    (0xea, 114),
];

pub fn hid_to_evdev(input: Input) -> Option<u16> {
    match input {
        Input::Button(n @ 1..=8) => Some(0x10f + n),
        Input::Key { page: 7, usage } => KEYBOARD.iter().find(|p| p.0 == usage).map(|p| p.1),
        Input::Key { page: 12, usage } => CONSUMER.iter().find(|p| p.0 == usage).map(|p| p.1),
        Input::Key {
            page: 1,
            usage: 0x81,
        } => Some(116),
        Input::Key {
            page: 1,
            usage: 0x82,
        } => Some(142),
        Input::Key {
            page: 1,
            usage: 0x83,
        } => Some(143),
        _ => None,
    }
}

/// A fallback only when the kernel supplies no HID MSC_SCAN identity.
pub fn evdev_to_hid(code: u16) -> Option<Input> {
    if (0x110..=0x117).contains(&code) {
        return Some(Input::Button(code - 0x10f));
    }
    KEYBOARD
        .iter()
        .find(|p| p.1 == code)
        .map(|p| Input::key(p.0))
        .or_else(|| {
            CONSUMER.iter().find(|p| p.1 == code).map(|p| Input::Key {
                page: 12,
                usage: p.0,
            })
        })
        .or(match code {
            142 => Some(Input::Key {
                page: 1,
                usage: 0x82,
            }),
            143 => Some(Input::Key {
                page: 1,
                usage: 0x83,
            }),
            _ => None,
        })
}

pub fn supported_inputs() -> impl Iterator<Item = Input> {
    KEYBOARD
        .iter()
        .map(|p| Input::key(p.0))
        .chain(CONSUMER.iter().map(|p| Input::Key {
            page: 12,
            usage: p.0,
        }))
        .chain((0x81..=0x83).map(|usage| Input::Key { page: 1, usage }))
        .chain((1..=8).map(Input::Button))
}
