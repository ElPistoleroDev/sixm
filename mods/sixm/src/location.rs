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
//! ([`crate::game_text`]). In test-12 and test-25 no street label the game
//! gave had words when SixM asked the lookup for any table, as written or
//! with its bytes swapped ([`WAYS`]). So each label is now watched
//! ([`crate::game_text::watch`]): when the game itself looks it up, SixM
//! asks the lookup again the way the game did (its selector and flag), and
//! failing that uses the words the game got. A way the game used for one
//! street is used for the others too. `mod sixm location` shows all of it.
//!
//! (test-25's "looked up by the game: yes" was SixM's own lookup: the hook
//! counted it too. It no longer does.)
//!
//! The area has no known way in: the title has no `GET_NAME_OF_ZONE`, and
//! what its zone natives take and give is not known well enough to call them.

use std::sync::Mutex;

use larp_mod_api::{Args, Mod, Vector3, game, natives as n};

use crate::game_text::{ANY_TABLE, Found, GameLookup};

/// The selector and flag the game's own lookup used for a street's label,
/// once one was seen to find it.
static LEARNED: Mutex<Option<(u64, bool)>> = Mutex::new(None);

fn learned() -> Option<(u64, bool)> {
    *LEARNED.lock().unwrap_or_else(|e| e.into_inner())
}

fn learn(game: &GameLookup) {
    if let GameLookup::Seen(seen) = game
        && seen.hit
    {
        *LEARNED.lock().unwrap_or_else(|e| e.into_inner()) = Some((seen.selector, seen.by_hash));
    }
}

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

/// The words of `label`: asked the way the game's own lookup asked (for
/// this label, or one learned from another street), else the words the
/// game got, else by the first of [`WAYS`]. `as_game(label, selector,
/// by_hash)` is the lookup.
fn words_for(
    label: u32,
    game: &GameLookup,
    learned: Option<(u64, bool)>,
    as_game: impl Fn(u32, u64, bool) -> Found,
) -> Option<String> {
    let some = |w: Option<String>| w.filter(|w| !w.trim().is_empty());
    if let GameLookup::Seen(seen) = game
        && seen.hit
    {
        if let Some(w) = some(words_in(as_game(label, seen.selector, seen.by_hash))) {
            return Some(w);
        }
        if let Some(w) = some(seen.words.clone()) {
            return Some(w);
        }
    }
    if let Some((selector, by_hash)) = learned
        && (selector, by_hash) != (ANY_TABLE, true)
        && let Some(w) = some(words_in(as_game(label, selector, by_hash)))
    {
        return Some(w);
    }
    first_words(label, |l| as_game(l, ANY_TABLE, true))
}

/// The words of a street's label, which is watched from now on.
fn words(label: u32) -> Option<String> {
    crate::game_text::watch(label);
    let game = crate::game_text::game_lookup(label);
    learn(&game);
    words_for(label, &game, learned(), crate::game_text::look_up_as)
}

/// What the game's own lookup of a label did, for the console.
fn describe_game(game: &GameLookup) -> String {
    match game {
        GameLookup::NotWatched => "can't be watched in this build".into(),
        GameLookup::NotYet => "not seen yet (watched from now: wait or walk a little, then location again)".into(),
        GameLookup::Seen(s) => {
            let yes = |b: bool| if b { "yes" } else { "no" };
            let got = match (s.hit, s.plain) {
                (false, _) => "nothing".to_owned(),
                (true, plain) => format!(
                    "{}, words {}",
                    if plain { "a plain text" } else { "another kind of text" },
                    s.words.as_ref().map_or_else(|| "none".to_owned(), |w| format!("{w:?}"))
                ),
            };
            format!(
                "{} times, selector {:016x}, by hash {}, out slot {}; it got {got}",
                s.times,
                s.selector,
                yes(s.by_hash),
                yes(s.out_given)
            )
        }
    }
}

/// The console's lines for one label: what the game wrote, what each way
/// finds, whether the game itself looked it up, what it passed and got, and
/// what asking its way again gives.
fn report(
    what: &str,
    written: [u32; 4],
    look_up: impl Fn(u32) -> Found,
    asked: impl Fn(u32) -> Option<(bool, usize)>,
    game: &GameLookup,
    as_game: impl Fn(u32, u64, bool) -> Found,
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
    lines.push(format!("  the game's own lookup: {}", describe_game(game)));
    if let GameLookup::Seen(s) = game {
        lines.push(format!(
            "  asked the game's way again: {}",
            describe(&as_game(label, s.selector, s.by_hash))
        ));
    }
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
    Some(names(labels(m, at)?, words))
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
    let watching = crate::game_text::research();
    // Watched before anything else, so the reports below show the state of
    // both labels.
    for label in [street[0], cross[0]] {
        crate::game_text::watch(label);
    }
    let (game_street, game_cross) =
        (crate::game_text::game_lookup(street[0]), crate::game_text::game_lookup(cross[0]));
    learn(&game_street);
    learn(&game_cross);
    let found = names((street[0], cross[0]), words);
    let language = m
        .native_exists(n::GET_CURRENT_LANGUAGE)
        .then(|| m.call(n::GET_CURRENT_LANGUAGE, &Args::new()))
        .flatten()
        .map_or_else(|| "?".to_owned(), |r| format!("{:#x}", r.0[0]));
    let mut lines = vec![format!("location {at}, game language {language}")];
    use crate::game_text::{look_up, look_up_as, was_asked};
    lines.extend(report("street", street, look_up, was_asked, &game_street, look_up_as));
    lines.extend(report("cross", cross, look_up, was_asked, &game_cross, look_up_as));
    lines.push(if !watching {
        "the game's text lookups: can't be watched in this build".to_owned()
    } else {
        let seen = crate::game_text::selectors();
        if seen.is_empty() {
            "the game's text lookups by selector: none seen yet (watched from now)".to_owned()
        } else {
            let each: Vec<String> = seen
                .iter()
                .map(|&(value, times, not_by_hash, sample)| {
                    let other = if not_by_hash > 0 { format!(", {not_by_hash} not by hash") } else { String::new() };
                    format!("{value:016x} x{times}{other} (e.g. {sample:08x})")
                })
                .collect();
            format!("the game's text lookups by selector: {}", each.join(" | "))
        }
    });
    if let Some((selector, by_hash)) = learned() {
        lines.push(format!("street way learned from the game: selector {selector:016x}, by hash {by_hash}"));
    }
    lines.push(format!("map.location gives: street {:?} | cross {:?}", found.street, found.cross));
    let text = lines.join("\n");
    m.log(&text);
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game_text::Seen;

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
        let as_game = |l: u32, _: u64, _: bool| tables(l);
        let lines = report("street", [0x0102_0304, 7, 0, 0], tables, |_| None, &GameLookup::NotWatched, as_game);
        assert_eq!(lines[0], "street: written 01020304 00000007 00000000 00000000");
        assert_eq!(lines[1], "  as written 01020304: a text without words");
        assert_eq!(lines[2], "  bytes swapped 04030201: \"Swapped Way\"");
        assert!(lines[3].contains("not watched"));
        assert_eq!(lines[4], "  the game's own lookup: can't be watched in this build");
        assert_eq!(lines.len(), 5);
        let lines = report("cross", [0x3333_3333, 0, 0, 0], tables, |_| Some((false, 12)), &GameLookup::NotYet, as_game);
        let other = "another kind of text (vtable outside the title, slot 1 outside the title)";
        assert_eq!(lines[1], format!("  as written 33333333: {other}, words none"));
        assert_eq!(lines[3], "  looked up by the game: not among the 12 labels kept");
        assert!(lines[4].contains("not seen yet"));
        let seen = GameLookup::Seen(Seen {
            selector: 0x0000_0001_0000_0002,
            by_hash: true,
            out_given: false,
            hit: true,
            plain: true,
            words: Some("Ocean Drive".into()),
            times: 3,
        });
        let lines = report("street", [0x1111_1111, 0, 0, 0], tables, |_| Some((true, 1)), &seen, as_game);
        assert_eq!(
            lines[4],
            "  the game's own lookup: 3 times, selector 0000000100000002, by hash yes, out slot no; \
             it got a plain text, words \"Ocean Drive\""
        );
        assert_eq!(lines[5], "  asked the game's way again: \"Ocean Drive\"");
        let none = report("cross", [0; 4], tables, |_| panic!("asked about 0"), &seen, as_game);
        assert_eq!(none, ["cross: written 00000000 00000000 00000000 00000000", "  none here"]);
    }

    fn seen(selector: u64, hit: bool, words: Option<&str>) -> GameLookup {
        GameLookup::Seen(Seen {
            selector,
            by_hash: true,
            out_given: true,
            hit,
            plain: true,
            words: words.map(str::to_owned),
            times: 1,
        })
    }

    /// Texts only found with selector 7.
    fn street_table(label: u32, selector: u64, _: bool) -> Found {
        match (label, selector) {
            (0x10, 7) => Found::Words("Vice Boulevard".into()),
            (0x20, 7) => Found::Words("Ocean Drive".into()),
            (0x1111_1111, ANY_TABLE) => Found::Words("Any Table".into()),
            _ => Found::Missing,
        }
    }

    #[test]
    fn the_games_own_way_wins() {
        // The game found it with selector 7: asked that way again.
        assert_eq!(words_for(0x10, &seen(7, true, None), None, street_table), Some("Vice Boulevard".into()));
        // Asked again it gives nothing: the words the game got.
        assert_eq!(words_for(0x30, &seen(7, true, Some("Got")), None, street_table), Some("Got".into()));
        // The game found nothing: its words are no help.
        assert_eq!(words_for(0x30, &seen(7, false, Some("Got")), None, street_table), None);
        // Not looked up by the game: the way learned from another street.
        assert_eq!(words_for(0x20, &GameLookup::NotYet, Some((7, true)), street_table), Some("Ocean Drive".into()));
        // Else any table, as before.
        assert_eq!(words_for(0x1111_1111, &GameLookup::NotWatched, None, street_table), Some("Any Table".into()));
        assert_eq!(words_for(0x20, &GameLookup::NotWatched, Some((ANY_TABLE, true)), street_table), None);
    }

    #[test]
    fn no_label_is_never_looked_up() {
        assert_eq!(names((0, 0), |_| panic!("asked for label 0")), Names::default());
    }
}
