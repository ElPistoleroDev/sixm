//! `map.location`: the street at a place and another one close by, usually
//! the one that crosses it, as the game writes them, in the language the
//! player's game is set to.
//!
//! `GET_STREET_NAME_AT_COORD` (title+0x445D900 -> 0x4486500) looks at up
//! to 10 of the closest road nodes within 40 m and writes two 32-bit text
//! labels: the street's, and the first different one's among those nodes, 0
//! without. Nothing known says the two must meet, so the second may be a
//! parallel or nearby road. VISE read that from the title's code
//! (letilav0/VISE, MIT, `docs/re-deep/zones-pathfind-scripts-1.0.2.1.md`,
//! build `1.0.2.1`); the slots agree with our catalog (`v q q`). No code is
//! taken from it.
//!
//! The words are the label's in the title's loaded texts
//! ([`crate::game_text`]). In test-12 no street label the game gave had
//! words that way (why is not known yet), so a label is now tried more than one way
//! ([`WAYS`]) and the first words win; `mod sixm location` shows what each
//! way finds, to learn from one look in the game which one is right.
//!
//! The area has no known way in: the title has no `GET_NAME_OF_ZONE`, and
//! what its zone natives take and give is not known well enough to call them.

use larp_mod_api::{Args, Mod, Vector3, game, natives as n};

use crate::game_text::Found;

/// What the game calls a place; `None` where it has no name, or the name's
/// text isn't loaded. `cross` is another street close by, usually the one
/// that crosses.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Names {
    pub(crate) street: Option<String>,
    pub(crate) cross: Option<String>,
}

/// Whether this build has the native, and its texts can be read.
pub(crate) fn supported(m: &Mod) -> bool {
    m.native_exists(n::GET_STREET_NAME_AT_COORD) && crate::game_text::readable()
}

/// What the game writes for `at`: the street's label first, then the other
/// one's, each with the three words after it (0 unless the native writes
/// more than a label).
fn written(m: &Mod, at: Vector3) -> Option<([u32; 4], [u32; 4])> {
    // Four bytes are written to each; the rest is room to spare until this
    // has been seen in the game.
    let (mut street, mut cross) = ([0u32; 4], [0u32; 4]);
    let args = Args::new().vector(at).ptr(street.as_mut_ptr()).ptr(cross.as_mut_ptr());
    m.call(n::GET_STREET_NAME_AT_COORD, &args)?;
    Some((street, cross))
}

/// The labels of the street at `at` and of the other one close by.
fn labels(m: &Mod, at: Vector3) -> Option<(u32, u32)> {
    written(m, at).map(|(street, cross)| (street[0], cross[0]))
}

/// A way to look a street's label up in the game's texts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Way {
    /// The label as the game writes it.
    AsWritten,
    /// Its bytes the other way round, in case the native writes it so.
    Swapped,
}

/// The ways, in the order they are tried.
const WAYS: [Way; 2] = [Way::AsWritten, Way::Swapped];

impl Way {
    fn label(self, label: u32) -> u32 {
        match self {
            Way::AsWritten => label,
            Way::Swapped => label.swap_bytes(),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Way::AsWritten => "as written",
            Way::Swapped => "bytes swapped",
        }
    }
}

/// The words a lookup gives: a plain text's, or those another kind of
/// entry points at.
fn words_in(found: Found) -> Option<String> {
    match found {
        Found::Words(w) => Some(w),
        Found::Other { words, .. } => words,
        _ => None,
    }
}

/// The words of `label` by the first of [`WAYS`] that gives any.
fn first_words(label: u32, look_up: impl Fn(u32) -> Found) -> Option<String> {
    WAYS.iter()
        .find_map(|way| words_in(look_up(way.label(label))).filter(|w| !w.trim().is_empty()))
}

/// What a lookup found, for the console.
fn describe(found: &Found) -> String {
    let at = |o: Option<usize>| o.map_or_else(|| "outside the title".to_owned(), |o| format!("title+{o:#x}"));
    match found {
        Found::Unreadable => "the game's texts can't be read in this build".into(),
        Found::Missing => "no text (not a label, or its texts aren't loaded)".into(),
        Found::Empty => "a text without words".into(),
        Found::Words(w) => format!("{w:?}"),
        Found::Other { vtable, getter, words } => format!(
            "another kind of text (vtable {}, slot 1 {}), words {}",
            at(*vtable),
            at(*getter),
            words.as_ref().map_or_else(|| "none".to_owned(), |w| format!("{w:?}"))
        ),
    }
}

/// The console's lines for one label: what the game wrote, what each way
/// finds, and whether the game itself looked it up.
fn report(
    what: &str,
    written: [u32; 4],
    look_up: impl Fn(u32) -> Found,
    asked: impl Fn(u32) -> Option<(bool, usize)>,
) -> Vec<String> {
    let label = written[0];
    let mut lines = vec![format!(
        "{what}: written {:08x} {:08x} {:08x} {:08x}",
        written[0], written[1], written[2], written[3]
    )];
    if label == 0 {
        lines.push("  none here".into());
        return lines;
    }
    for way in WAYS {
        let l = way.label(label);
        lines.push(format!("  {} {l:08x}: {}", way.name(), describe(&look_up(l))));
    }
    lines.push(match asked(label) {
        None => "  looked up by the game: not watched (gametext asked on)".into(),
        Some((true, _)) => "  looked up by the game: yes".into(),
        Some((false, kept)) => format!("  looked up by the game: not among the {kept} labels kept"),
    });
    lines
}

/// The names of two labels, each by `words`.
fn names((street, cross): (u32, u32), words: impl Fn(u32) -> Option<String>) -> Names {
    let name = |label: u32| {
        if label == 0 {
            return None;
        }
        words(label).filter(|w| !w.trim().is_empty())
    };
    Names {
        street: name(street),
        cross: if cross == street { None } else { name(cross) },
    }
}

/// The names at `at`, or where the player's own ped is. `None` without a
/// ped, or if the game can't be asked.
pub(crate) fn look(m: &Mod, at: Option<Vector3>) -> Option<Names> {
    let at = match at {
        Some(at) => at,
        None => game::coords(m, game::player_ped(m)?)?,
    };
    Some(names(labels(m, at)?, |l| first_words(l, crate::game_text::look_up)))
}

/// `mod sixm location [x y z]`: what the game gives for a place, to check it
/// against the map.
pub(crate) fn command(m: &Mod, args: &[&str]) -> Result<String, String> {
    let at = match args {
        [] => game::player_ped(m).and_then(|p| game::coords(m, p)).ok_or("no player")?,
        [x, y, z] => {
            let number = |w: &str| {
                w.parse::<f32>()
                    .ok()
                    .filter(|v| v.is_finite() && v.abs() <= 100_000.0)
                    .ok_or_else(|| format!("`{w}` is no coordinate"))
            };
            Vector3::new(number(x)?, number(y)?, number(z)?)
        }
        _ => return Err("location [x y z]".into()),
    };
    if !supported(m) {
        return Err("this build's street names can't be read".into());
    }
    let (street, cross) = written(m, at).ok_or("the game could not be asked")?;
    let found = names((street[0], cross[0]), |l| first_words(l, crate::game_text::look_up));
    let language = m
        .native_exists(n::GET_CURRENT_LANGUAGE)
        .then(|| m.call(n::GET_CURRENT_LANGUAGE, &Args::new()))
        .flatten()
        .map_or_else(|| "?".to_owned(), |r| format!("{:#x}", r.0[0]));
    let mut lines = vec![format!("location {at}, game language {language}")];
    lines.extend(report("street", street, crate::game_text::look_up, crate::game_text::was_asked));
    lines.extend(report("cross", cross, crate::game_text::look_up, crate::game_text::was_asked));
    lines.push(format!("map.location gives: street {:?} | cross {:?}", found.street, found.cross));
    let text = lines.join("\n");
    m.log(&text);
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(label: u32) -> Option<String> {
        match label {
            1 => Some("Ocean Drive".into()),
            2 => Some("5th Street".into()),
            3 => Some(" ".into()),
            _ => None,
        }
    }

    #[test]
    fn a_label_without_words_is_no_name() {
        let street = Some("Ocean Drive".to_owned());
        let cross = Some("5th Street".to_owned());
        assert_eq!(names((1, 2), words), Names { street: street.clone(), cross });
        assert_eq!(names((1, 0), words), Names { street: street.clone(), cross: None });
        // The same street is not another one.
        assert_eq!(names((1, 1), words), Names { street, cross: None });
        // Open country, a text that isn't loaded, an empty one.
        assert_eq!(names((0, 0), words), Names::default());
        assert_eq!(names((9, 3), words), Names::default());
    }

    fn tables(label: u32) -> Found {
        match label {
            0x1111_1111 => Found::Words("Ocean Drive".into()),
            0x2222_2222 => Found::Other { vtable: Some(0x10), getter: None, words: Some("5th Street".into()) },
            0x3333_3333 => Found::Other { vtable: None, getter: None, words: None },
            0x4444_4444 => Found::Words(" ".into()),
            0x0403_0201 => Found::Words("Swapped Way".into()),
            0x0102_0304 | 0x5555_5555 => Found::Empty,
            _ => Found::Missing,
        }
    }

    #[test]
    fn the_first_way_with_words_wins() {
        assert_eq!(first_words(0x1111_1111, tables), Some("Ocean Drive".into()));
        // Another kind of text gives what it points at, if that reads as words.
        assert_eq!(first_words(0x2222_2222, tables), Some("5th Street".into()));
        assert_eq!(first_words(0x3333_3333, tables), None);
        // Blank words are none, and the next way is tried.
        assert_eq!(first_words(0x4444_4444, tables), None);
        assert_eq!(first_words(0x0102_0304, tables), Some("Swapped Way".into()));
        assert_eq!(first_words(0x5555_5555, tables), None);
        assert_eq!(first_words(0x6666_6666, tables), None);
    }

    #[test]
    fn the_report_shows_every_way() {
        let lines = report("street", [0x0102_0304, 7, 0, 0], tables, |_| None);
        assert_eq!(lines[0], "street: written 01020304 00000007 00000000 00000000");
        assert_eq!(lines[1], "  as written 01020304: a text without words");
        assert_eq!(lines[2], "  bytes swapped 04030201: \"Swapped Way\"");
        assert!(lines[3].contains("not watched"));
        let lines = report("cross", [0x3333_3333, 0, 0, 0], tables, |_| Some((false, 12)));
        let other = "another kind of text (vtable outside the title, slot 1 outside the title)";
        assert_eq!(lines[1], format!("  as written 33333333: {other}, words none"));
        assert_eq!(lines[3], "  looked up by the game: not among the 12 labels kept");
        let none = report("cross", [0; 4], tables, |_| panic!("asked about 0"));
        assert_eq!(none, ["cross: written 00000000 00000000 00000000 00000000", "  none here"]);
    }

    #[test]
    fn no_label_is_never_looked_up() {
        assert_eq!(names((0, 0), |_| panic!("asked for label 0")), Names::default());
    }
}
