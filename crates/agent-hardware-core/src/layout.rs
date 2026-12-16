//! Keyboard layouts: which keys, with which modifiers, type a character where the OS reads
//! the keyboard through a given layout. A USB keyboard sends key positions, not
//! characters; the OS's layout turns them into text, so typing "z" on a German machine
//! means pressing the key a US keyboard has "y" on.
//!
//! The tables are XKB's default variants (xkeyboard-config's `symbols/us`, `gb`, `de`,
//! `fr`, `es`, `it`, `tr`; Windows' layouts of the same names agree on everything listed here):
//! for each key, what it gives at levels 1 to 4 (none, Shift, AltGr, Shift+AltGr). A
//! character no key gives is typed with a dead key the layout has, then its base letter.

use crate::{Error, Key, Result};
use std::collections::HashMap;

named_enum!(
    /// A keyboard layout the OS reads the keyboard through.
    Layout, "keyboard layout" {
    Us => "us" | "en-us",
    Gb => "gb" | "uk" | "en-gb",
    De => "de" | "de-de",
    Fr => "fr" | "fr-fr",
    Es => "es" | "es-es",
    It => "it" | "it-it",
    Tr => "tr" | "tr-tr",
});

// named_enum! derives a fixed set of traits, so Default is written out.
#[allow(clippy::derivable_impls)]
impl Default for Layout {
    fn default() -> Self {
        Layout::Us
    }
}

impl Layout {
    /// The layout of a Windows keyboard layout handle (HKL), or what it is if no table here
    /// matches. The low word is the input language, the high word the keyboard: the
    /// language id whose default layout it is (KLID 0000xxxx), or 0xFxxx for a variant such
    /// as US-International or Turkish F. So "English (UK), Turkish Q" is 0x041F0809.
    pub fn from_windows_hkl(hkl: u32) -> std::result::Result<Layout, String> {
        match hkl >> 16 {
            0x0409 => Ok(Layout::Us),
            0x0809 => Ok(Layout::Gb),
            0x0407 => Ok(Layout::De),
            0x040C => Ok(Layout::Fr),
            0x040A => Ok(Layout::Es),
            0x0410 => Ok(Layout::It),
            0x041F => Ok(Layout::Tr),
            _ => Err(format!("Windows keyboard layout {hkl:08X}")),
        }
    }

    /// The layout of a macOS keyboard input source (`com.apple.keylayout.Turkish-QWERTY-PC`),
    /// or what it is if no table here matches. Apple's own national layouts put symbols on
    /// other keys than the PC ones (German's `@` is Option-L, not AltGr-Q), so only the US
    /// layouts and Apple's PC variants have tables; Option is AltGr on those.
    pub fn from_macos(id: &str) -> std::result::Result<Layout, String> {
        match id.strip_prefix("com.apple.keylayout.").unwrap_or(id) {
            "US" | "ABC" => Ok(Layout::Us),
            "British-PC" => Ok(Layout::Gb),
            "French-PC" => Ok(Layout::Fr),
            "Turkish-QWERTY-PC" => Ok(Layout::Tr),
            _ => Err(format!("macOS keyboard layout {id}")),
        }
    }

    /// The layout of an XKB layout and variant (`setxkbmap -query`, `/etc/default/keyboard`),
    /// or what it is if no table here matches. Only the default variants have tables.
    pub fn from_xkb(layout: &str, variant: &str) -> std::result::Result<Layout, String> {
        let known = match layout {
            "us" => Some(Layout::Us),
            "gb" => Some(Layout::Gb),
            "de" => Some(Layout::De),
            "fr" => Some(Layout::Fr),
            "es" => Some(Layout::Es),
            "it" => Some(Layout::It),
            "tr" => Some(Layout::Tr),
            _ => None,
        };
        match known {
            Some(l) if variant.is_empty() => Ok(l),
            _ if variant.is_empty() => Err(format!("XKB layout {layout}")),
            _ => Err(format!("XKB layout {layout}({variant})")),
        }
    }
}

/// One key press: the key, with Shift and AltGr (the right Alt key) held or not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stroke {
    pub key: Key,
    pub shift: bool,
    pub altgr: bool,
}

/// The accents of dead keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Accent {
    Circumflex,
    Diaeresis,
    Acute,
    Grave,
    Tilde,
}

use Key::*;

/// The keys of each row, left to right, as a US keyboard names them. The ISO key beside
/// the left Shift (HID 0x64, `<LSGT>` in XKB) comes last so a key on every keyboard wins.
const NUMBERS: [Key; 13] = [Grave, D1, D2, D3, D4, D5, D6, D7, D8, D9, D0, Minus, Equal];
const TOP: [Key; 12] = [Q, W, E, R, T, Y, U, I, O, P, LeftBracket, RightBracket];
const HOME: [Key; 12] = [A, S, D, F, G, H, J, K, L, Semicolon, Apostrophe, Backslash];
const BOTTOM: [Key; 11] = [Z, X, C, V, B, N, M, Comma, Period, Slash, Iso102];

/// A layout's rows: each a cell per key, a cell the characters at levels 1 to 4 (fewer
/// when the rest give nothing), `◌` where a level gives nothing or is a dead key.
struct Table {
    rows: [&'static str; 4],
    dead: &'static [(Key, usize, Accent)],
}

/// No character in a cell.
const NONE: char = '◌';

fn table(layout: Layout) -> Table {
    match layout {
        Layout::Us => Table {
            rows: [
                "`~ 1! 2@ 3# 4$ 5% 6^ 7& 8* 9( 0) -_ =+",
                "qQ wW eE rR tT yY uU iI oO pP [{ ]}",
                "aA sS dD fF gG hH jJ kK lL ;: '\" \\|",
                "zZ xX cC vV bB nN mM ,< .> /? ◌",
            ],
            dead: &[],
        },
        Layout::Gb => Table {
            rows: [
                "`¬ 1! 2\" 3£ 4$€ 5% 6^ 7& 8* 9( 0) -_ =+",
                "qQ wW eE rR tT yY uU iI oO pP [{ ]}",
                "aA sS dD fF gG hH jJ kK lL ;: '@ #~",
                "zZ xX cC vV bB nN mM ,< .> /? \\|",
            ],
            dead: &[],
        },
        Layout::De => Table {
            rows: [
                "◌° 1! 2\"² 3§³ 4$ 5% 6& 7/{ 8([ 9)] 0=} ß?\\ ◌◌",
                "qQ@ wW eE€ rR tT zZ uU iI oO pP üÜ +*~",
                "aA sS dD fF gG hH jJ kK lL öÖ äÄ #'",
                "yY xX cC vV bB nN mMµ ,; .: -_ <>|",
            ],
            dead: &[
                (Grave, 0, Accent::Circumflex),
                (Equal, 0, Accent::Acute),
                (Equal, 1, Accent::Grave),
            ],
        },
        Layout::Fr => Table {
            rows: [
                "² &1 é2~ \"3# '4{ (5[ -6| è7` _8\\ ç9^ à0@ )°] =+}",
                "aA zZ eE€ rR tT yY uU iI oO pP ◌◌ $£¤",
                "qQ sS dD fF gG hH jJ kK lL mM ù% *µ",
                "wW xX cC vV bB nN ,? ;. :/ !§ <>",
            ],
            dead: &[
                (LeftBracket, 0, Accent::Circumflex),
                (LeftBracket, 1, Accent::Diaeresis),
            ],
        },
        Layout::Es => Table {
            rows: [
                "ºª\\ 1!| 2\"@ 3·# 4$~ 5% 6&¬ 7/ 8( 9) 0= '? ¡¿",
                "qQ wW eE€ rR tT yY uU iI oO pP ◌◌[ +*]",
                "aA sS dD fF gG hH jJ kK lL ñÑ ◌◌{ çÇ}",
                "zZ xX cC vV bB nN mM ,; .: -_ <>",
            ],
            dead: &[
                (LeftBracket, 0, Accent::Grave),
                (LeftBracket, 1, Accent::Circumflex),
                (Apostrophe, 0, Accent::Acute),
                (Apostrophe, 1, Accent::Diaeresis),
            ],
        },
        Layout::It => Table {
            rows: [
                "\\| 1! 2\" 3£ 4$ 5% 6& 7/ 8( 9) 0= '? ì^",
                "qQ wW eE€ rR tT yY uU iI oO pP èé[ +*]",
                "aA sS dD fF gG hH jJ kK lL òç@ à°# ù§",
                "zZ xX cC vV bB nN mM ,; .: -_ <>",
            ],
            dead: &[],
        },
        // Turkish Q: levels 1 to 3, and only where XKB and Windows agree (Windows checked by
        // typing every character into Chrome). They differ on most AltGr letters (AltGr+a is
        // â in XKB, æ on Windows; AltGr+ı is î, i), on AltGr+6 and AltGr+ü (~, a dead key on
        // Windows), and on every dead key, so no accent is typed through one here.
        Layout::Tr => Table {
            rows: [
                "\"é< 1!> 2'£ 3^# 4+$ 5%½ 6& 7/{ 8([ 9)] 0=} *?\\ -_|",
                "qQ@ wW eE€ rR tT₺ yY uU ıI oO pP ğĞ üÜ",
                "aA sSß dD fF gG hH jJ kK lL şŞ iİ ,;",
                "zZ xX cC vV bB nN mM öÖ çÇ .: <>|",
            ],
            dead: &[],
        },
    }
}

/// What a dead key followed by a letter (or a space, for the accent itself) types, as
/// XKB's Compose rules (`en_US.UTF-8/Compose`) and Windows' dead keys do. A space after
/// the acute or the diaeresis is left out: X gives `'` and `"`, Windows `´` and `¨`.
const COMPOSED: &[(Accent, &str, &str)] = &[
    (Accent::Circumflex, "aeiouAEIOU ", "âêîôûÂÊÎÔÛ^"),
    (Accent::Diaeresis, "aeiouyAEIOU", "äëïöüÿÄËÏÖÜ"),
    (Accent::Acute, "aeiouyAEIOUY", "áéíóúýÁÉÍÓÚÝ"),
    (Accent::Grave, "aeiouAEIOU ", "àèìòùÀÈÌÒÙ`"),
    (Accent::Tilde, "anoANO ", "ãñõÃÑÕ~"),
];

/// A layout, ready to look characters up.
pub struct Keymap {
    layout: Layout,
    keys: HashMap<char, Stroke>,
    dead: HashMap<Accent, Stroke>,
}

impl Keymap {
    pub fn new(layout: Layout) -> Keymap {
        let table = table(layout);
        let mut keys: HashMap<char, Stroke> = HashMap::new();
        let mut dead = HashMap::new();
        let level = |l: usize| (l % 2 == 1, l >= 2);
        // Fewest modifiers first: a character two keys give comes from the plainer one.
        for l in 0..4 {
            for (row, keys_of_row) in
                table
                    .rows
                    .iter()
                    .zip([&NUMBERS[..], &TOP[..], &HOME[..], &BOTTOM[..]])
            {
                for (cell, &key) in row.split(' ').zip(keys_of_row) {
                    let Some(c) = cell.chars().nth(l).filter(|c| *c != NONE) else {
                        continue;
                    };
                    let (shift, altgr) = level(l);
                    keys.entry(c).or_insert(Stroke { key, shift, altgr });
                }
            }
        }
        for &(key, l, accent) in table.dead {
            let (shift, altgr) = level(l);
            dead.insert(accent, Stroke { key, shift, altgr });
        }
        for (c, key) in [(' ', Space), ('\n', Enter), ('\t', Tab)] {
            keys.insert(
                c,
                Stroke {
                    key,
                    shift: false,
                    altgr: false,
                },
            );
        }
        Keymap { layout, keys, dead }
    }

    pub fn layout(&self) -> Layout {
        self.layout
    }

    /// The presses that type `c`: one key, or a dead key and then a letter or a space.
    pub fn strokes(&self, c: char) -> Option<Vec<Stroke>> {
        if let Some(s) = self.keys.get(&c) {
            return Some(vec![*s]);
        }
        COMPOSED.iter().find_map(|(accent, bases, composed)| {
            let i = composed.chars().position(|x| x == c)?;
            let base = bases.chars().nth(i)?;
            Some(vec![*self.dead.get(accent)?, *self.keys.get(&base)?])
        })
    }

    /// Every character this layout types, with the presses for each.
    pub fn all(&self) -> Vec<(char, Vec<Stroke>)> {
        let mut chars: Vec<char> = self
            .keys
            .keys()
            .copied()
            .chain(COMPOSED.iter().flat_map(|(_, _, c)| c.chars()))
            .collect();
        chars.sort();
        chars.dedup();
        chars
            .into_iter()
            .filter_map(|c| self.strokes(c).map(|s| (c, s)))
            .collect()
    }

    /// The presses for all of `text`, or which character this layout cannot type.
    pub fn text(&self, text: &str) -> Result<Vec<Stroke>> {
        let mut out = Vec::new();
        for (i, c) in text.chars().enumerate() {
            let strokes = self.strokes(c).ok_or_else(|| {
                Error::invalid(format!("'{}' cannot be typed on the {} keyboard layout", c.escape_default(), self.layout.name()))
                    .with_details(serde_json::json!({ "index": i, "layout": self.layout.name(), "layouts": Layout::ALL.iter().map(|l| l.name()).collect::<Vec<_>>() }))
            })?;
            out.extend(strokes);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(key: Key, shift: bool, altgr: bool) -> Stroke {
        Stroke { key, shift, altgr }
    }

    #[test]
    fn every_table_fills_its_rows() {
        for &layout in Layout::ALL {
            let t = table(layout);
            for (row, keys) in
                t.rows
                    .iter()
                    .zip([NUMBERS.len(), TOP.len(), HOME.len(), BOTTOM.len()])
            {
                assert_eq!(row.split(' ').count(), keys, "{layout}: {row}");
            }
        }
    }

    #[test]
    fn us_types_ascii_as_before() {
        let us = Keymap::new(Layout::Us);
        assert_eq!(us.strokes('a'), Some(vec![press(A, false, false)]));
        assert_eq!(us.strokes('A'), Some(vec![press(A, true, false)]));
        assert_eq!(us.strokes('<'), Some(vec![press(Comma, true, false)]));
        assert_eq!(us.strokes('\n'), Some(vec![press(Enter, false, false)]));
        assert!(us.strokes('é').is_none() && us.strokes('£').is_none());
        assert_eq!(
            (32u8..127)
                .filter(|b| us.strokes(*b as char).is_none())
                .count(),
            0,
            "every printable ASCII character"
        );
    }

    #[test]
    fn other_layouts_move_keys_and_use_altgr_and_dead_keys() {
        let de = Keymap::new(Layout::De);
        assert_eq!(de.strokes('z'), Some(vec![press(Y, false, false)]));
        assert_eq!(de.strokes('@'), Some(vec![press(Q, false, true)]));
        assert_eq!(de.strokes('|'), Some(vec![press(Iso102, false, true)]));
        assert_eq!(
            de.strokes('é'),
            Some(vec![press(Equal, false, false), press(E, false, false)])
        );
        assert_eq!(
            de.strokes('^'),
            Some(vec![press(Grave, false, false), press(Space, false, false)])
        );
        let fr = Keymap::new(Layout::Fr);
        assert_eq!(fr.strokes('1'), Some(vec![press(D1, true, false)]));
        assert_eq!(fr.strokes('m'), Some(vec![press(Semicolon, false, false)]));
        assert_eq!(
            fr.strokes('ê'),
            Some(vec![
                press(LeftBracket, false, false),
                press(E, false, false)
            ])
        );
        assert_eq!(
            Keymap::new(Layout::Gb).strokes('"'),
            Some(vec![press(D2, true, false)])
        );
        let err = de.text("ok ✓").unwrap_err();
        assert_eq!(err.details.as_ref().unwrap()["index"], 3);
        assert_eq!(Layout::parse("UK").unwrap(), Layout::Gb);
    }

    #[test]
    fn turkish_q_moves_punctuation_and_has_dotless_i() {
        let tr = Keymap::new(Layout::Tr);
        assert_eq!(tr.strokes('ı'), Some(vec![press(I, false, false)]));
        assert_eq!(tr.strokes('i'), Some(vec![press(Apostrophe, false, false)]));
        assert_eq!(tr.strokes('İ'), Some(vec![press(Apostrophe, true, false)]));
        assert_eq!(tr.strokes(','), Some(vec![press(Backslash, false, false)]));
        assert_eq!(tr.strokes('.'), Some(vec![press(Slash, false, false)]));
        assert_eq!(tr.strokes('ö'), Some(vec![press(Comma, false, false)]));
        assert_eq!(tr.strokes('@'), Some(vec![press(Q, false, true)]));
        assert_eq!(
            tr.strokes('<'),
            Some(vec![press(Iso102, false, false)]),
            "the plain key, not AltGr on the left of 1"
        );
        assert!(tr.text("Hello, World! 123").is_ok());
    }

    #[test]
    fn host_layouts() {
        assert_eq!(Layout::from_windows_hkl(0x0409_0409), Ok(Layout::Us));
        assert_eq!(
            Layout::from_windows_hkl(0x041F_0809),
            Ok(Layout::Tr),
            "English (UK) input with a Turkish Q keyboard"
        );
        assert!(
            Layout::from_windows_hkl(0xF002_041F).is_err(),
            "a variant (Turkish F style)"
        );
        assert_eq!(Layout::from_xkb("tr", ""), Ok(Layout::Tr));
        assert_eq!(
            Layout::from_xkb("de", "nodeadkeys"),
            Err("XKB layout de(nodeadkeys)".to_string())
        );
        assert!(Layout::from_xkb("dvorak", "").is_err());
        assert_eq!(
            Layout::from_macos("com.apple.keylayout.Turkish-QWERTY-PC"),
            Ok(Layout::Tr)
        );
        assert_eq!(
            Layout::from_macos("com.apple.keylayout.ABC"),
            Ok(Layout::Us)
        );
        assert!(
            Layout::from_macos("com.apple.keylayout.German").is_err(),
            "Apple's German is not the PC one"
        );
    }
}
