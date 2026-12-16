//! `idlecam on|off`: a temporary, read-only trace to learn which camera the
//! game shows by itself after a while without input. It writes nothing to
//! the game and hooks nothing. While on, it looks once a frame and logs, as
//! lines starting `idlecam:`, what changed: four natives that only answer,
//! and the camera director's contexts as [`crate::crash_cam`] describes
//! them. It stops by itself after [`LIMIT`] or [`MOST_LINES`].
//!
//! The list at the director's +280h is read as a pointer to pointers. It
//! cannot lie in the director itself: +290h, 16 bytes on, is another field,
//! so there is room for two there, and crash_cam's author counted 14
//! (pull request 185). That each entry is a pointer is not written down
//! anywhere, so it is checked: contexts are logged only while the crash
//! camera's hash is found through one of them.

use larp_mod_api::{Args, Mod, catalog, natives as n};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

const LIMIT: Duration = Duration::from_secs(15 * 60);
const MOST_LINES: u32 = 1500;
/// What is seen within this long is put together before it is compared, so a
/// flag that comes and goes every other frame is one change, not hundreds.
const WINDOW: Duration = Duration::from_millis(250);

/// The pointer to the camera director, from the title's base, and its
/// fields (see [`crate::crash_cam`]).
const DIRECTOR: usize = 0x98C_1478;
const COUNT: usize = 0x27C;
const LIST: usize = 0x280;
const SHOWED_BEFORE: usize = 0x290;
const VIEW: usize = 0x3F6;
/// A context's flags; what it points at first is its settings.
const FLAGS: usize = 0x34;
const MOST_CONTEXTS: usize = 64;

/// The natives asked. The last two have no settled name: either may be
/// "the idle camera is showing" (public lists disagree).
const ASKED: [(&str, u64); 4] = [
    ("cinematic", n::IS_CINEMATIC_CAM_RENDERING),
    ("gameplay", n::IS_GAMEPLAY_CAM_RENDERING),
    ("7A1B32DF74B52D9A", 0x7A1B_32DF_74B5_2D9A),
    ("E140157F368C1995", 0xE140_157F_368C_1995),
];

/// Whether the catalog has `hash` as taking nothing and answering one value,
/// as it has every yes-or-no native without arguments.
fn only_answers(hash: u64) -> bool {
    catalog::info(hash).is_some_and(|i| i.args.is_empty() && i.result == "q" && !i.stub)
}

#[derive(Clone, Copy, PartialEq, Debug)]
struct Context {
    hash: u32,
    flags: u8,
}

#[derive(Clone, PartialEq, Debug)]
struct Seen {
    online: bool,
    answers: [Option<bool>; 4],
    /// The director's byte at +3F6h (bit 4: the player's cinematic view).
    view: Option<u8>,
    /// Which context the director's +290h names, if one of the list.
    before: Option<usize>,
    contexts: Result<Vec<Context>, &'static str>,
}

struct Trace {
    base: usize,
    began: Instant,
    window: Instant,
    gathered: Option<Seen>,
    logged: Option<Seen>,
    lines: u32,
}

static TRACE: Mutex<Option<Trace>> = Mutex::new(None);

fn trace() -> MutexGuard<'static, Option<Trace>> {
    TRACE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The `N` bytes at `at`, if they can be read.
fn read<const N: usize>(at: usize) -> Option<[u8; N]> {
    let mut b = [0u8; N];
    crate::pool::copy(at, &mut b).then_some(b)
}

/// The address in `b`, 8 bytes.
fn word(b: &[u8]) -> usize {
    u64::from_le_bytes(b.try_into().expect("8 bytes")) as usize
}

fn pointer(at: usize) -> Option<usize> {
    read(at)
        .map(|b| u64::from_le_bytes(b) as usize)
        .filter(|&p| p != 0)
}

/// Where the director's contexts are, and what each says.
fn contexts(director: usize) -> Result<(Vec<usize>, Vec<Context>), &'static str> {
    let count = read(director.wrapping_add(COUNT)).ok_or("the count can't be read")?;
    let count = u32::from_le_bytes(count) as usize;
    // Up to two could lie in the director itself.
    if !(3..=MOST_CONTEXTS).contains(&count) {
        return Err("an unexpected count");
    }
    let list = pointer(director.wrapping_add(LIST)).ok_or("no list")?;
    let mut raw = vec![0u8; count * 8];
    if !crate::pool::copy(list, &mut raw) {
        return Err("the list can't be read");
    }
    let mut places = Vec::with_capacity(count);
    let mut all = Vec::with_capacity(count);
    for entry in raw.chunks_exact(8) {
        let at = word(entry);
        let head: [u8; FLAGS + 1] = read(at).ok_or("a context can't be read")?;
        let hash = read(word(&head[..8])).ok_or("a context's settings can't be read")?;
        places.push(at);
        all.push(Context {
            hash: u32::from_le_bytes(hash),
            flags: head[FLAGS],
        });
    }
    if !all.iter().any(|c| c.hash == crate::crash_cam::CRASH) {
        return Err("the crash camera is not among them; the list is not as expected");
    }
    Ok((places, all))
}

fn look(m: &Mod, base: usize) -> Seen {
    let answers = ASKED.map(|(_, hash)| {
        only_answers(hash)
            .then(|| m.call(hash, &Args::new()).map(|r| r.bool()))
            .flatten()
    });
    let mut seen = Seen {
        online: crate::net::joined(),
        answers,
        view: None,
        before: None,
        contexts: Err("no camera director"),
    };
    let Some(director) = pointer(base + DIRECTOR) else {
        return seen;
    };
    seen.view = read::<1>(director.wrapping_add(VIEW)).map(|b| b[0]);
    seen.contexts = contexts(director).map(|(places, all)| {
        seen.before = pointer(director.wrapping_add(SHOWED_BEFORE))
            .and_then(|shown| places.iter().position(|&p| p == shown));
        all
    });
    seen
}

/// Adds a frame to what its window has: flags seen in any of its frames
/// stay, the rest is as of the last frame.
fn gather(window: Option<Seen>, mut now: Seen) -> Seen {
    let Some(was) = window else { return now };
    if let (Some(a), Some(b)) = (was.view, now.view.as_mut()) {
        *b |= a;
    }
    if let (Ok(a), Ok(b)) = (&was.contexts, &mut now.contexts)
        && a.len() == b.len()
    {
        for (a, b) in a.iter().zip(b) {
            if a.hash == b.hash {
                b.flags |= a.flags;
            }
        }
    }
    now
}

fn answer(a: Option<bool>) -> &'static str {
    match a {
        Some(true) => "yes",
        Some(false) => "no",
        None => "unknown",
    }
}

/// What `now` has that `was` had not (everything, with no `was`).
fn changes(was: Option<&Seen>, now: &Seen) -> Option<String> {
    let mut out = Vec::new();
    if was.is_none_or(|w| w.online != now.online) {
        out.push(format!("online {}", answer(Some(now.online))));
    }
    for (i, (name, _)) in ASKED.iter().enumerate() {
        if was.is_none_or(|w| w.answers[i] != now.answers[i]) {
            out.push(format!("{name} {}", answer(now.answers[i])));
        }
    }
    if was.is_none_or(|w| w.view != now.view) {
        out.push(match now.view {
            Some(v) => format!("view {v:02X}"),
            None => "view unknown".into(),
        });
    }
    if was.is_none_or(|w| w.before != now.before) {
        let hash = now
            .before
            .and_then(|i| now.contexts.as_ref().ok()?.get(i).map(|c| (i, c.hash)));
        out.push(match hash {
            Some((i, hash)) => format!("shown #{i} {hash:08X}"),
            None => "shown none of the list".into(),
        });
    }
    match &now.contexts {
        Err(why) => {
            if was.is_none_or(|w| w.contexts != now.contexts) {
                out.push(format!("contexts not read: {why}"));
            }
        }
        Ok(all) => {
            let old = was.and_then(|w| w.contexts.as_ref().ok());
            for (i, c) in all.iter().enumerate() {
                if old.and_then(|o| o.get(i)) != Some(c) {
                    out.push(format!("#{i} {:08X} flags {:02X}", c.hash, c.flags));
                }
            }
        }
    }
    (!out.is_empty()).then(|| out.join(", "))
}

/// Each frame, with the screen faded in; nothing unless it was turned on.
pub fn tick(m: &Mod) {
    let mut guard = trace();
    let Some(t) = guard.as_mut() else { return };
    let over = if t.began.elapsed() >= LIMIT {
        Some("15 minutes are over")
    } else if t.lines >= MOST_LINES {
        Some("the most lines are logged")
    } else {
        None
    };
    if let Some(why) = over {
        *guard = None;
        return m.log(&format!("idlecam: stopped: {why}"));
    }
    let seen = gather(t.gathered.take(), look(m, t.base));
    if t.window.elapsed() < WINDOW {
        t.gathered = Some(seen);
        return;
    }
    t.window = Instant::now();
    if let Some(line) = changes(t.logged.as_ref(), &seen) {
        t.lines += 1;
        m.log(&format!(
            "idlecam: {:.1} s: {line}",
            t.began.elapsed().as_secs_f32()
        ));
        t.logged = Some(seen);
    }
}

/// F9's `idlecam on|off`; `idlecam` alone says what is kept off
/// ([`crate::crash_cam::command`]).
pub fn command(m: &Mod, what: Option<&str>) -> Result<String, String> {
    let line = match what {
        Some("on") => {
            let mut t = trace();
            if t.is_some() {
                return Err("idlecam: on already".into());
            }
            match crate::crash_cam::confirmed() {
                Some(base) => {
                    let now = Instant::now();
                    *t = Some(Trace {
                        base,
                        began: now,
                        window: now,
                        gathered: None,
                        logged: None,
                        lines: 0,
                    });
                    "idlecam: on; it only reads, and stops by itself after 15 minutes"
                }
                None => "idlecam: not on: another build of the title, or changed code",
            }
        }
        Some("off") => match trace().take() {
            Some(_) => "idlecam: off",
            None => return Err("idlecam: not on".into()),
        },
        None => return crate::crash_cam::command(m),
        _ => return Err("idlecam [on|off]".into()),
    };
    m.log(line);
    Ok(line.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(flags: u8) -> Seen {
        Seen {
            online: true,
            answers: [Some(false), Some(true), Some(false), None],
            view: Some(0),
            before: None,
            contexts: Ok(vec![
                Context {
                    hash: crate::crash_cam::CRASH,
                    flags: 0,
                },
                Context {
                    hash: 0x5B52_79AC,
                    flags,
                },
            ]),
        }
    }

    #[test]
    fn only_natives_that_take_nothing_and_answer_are_asked() {
        for (name, hash) in ASKED {
            assert!(only_answers(hash), "{name}");
        }
        assert!(!only_answers(n::DOES_CAM_EXIST), "it takes a camera");
        assert!(!only_answers(0), "there is none");
    }

    #[test]
    fn only_what_changed_is_logged() {
        let was = seen(0x10);
        assert!(changes(None, &was).unwrap().contains("#0 8EDAEADB flags 00"));
        assert_eq!(changes(Some(&was), &was), None);
        let mut now = seen(0x19);
        now.before = Some(1);
        assert_eq!(
            changes(Some(&was), &now).as_deref(),
            Some("shown #1 5B5279AC, #1 5B5279AC flags 19")
        );
    }

    #[test]
    fn a_flag_that_comes_and_goes_stays_for_its_window() {
        let window = gather(Some(seen(0x09)), seen(0x10));
        assert_eq!(window, seen(0x19));
        assert_eq!(gather(None, seen(0x10)), seen(0x10));
    }

    /// The list is followed only when it leads to the crash camera.
    #[test]
    fn contexts_are_read_through_the_list_and_checked() {
        let settings = [0x1111u32, crate::crash_cam::CRASH, 0x2222];
        let mut heads = [[0u64; 8]; 3];
        for (head, hash) in heads.iter_mut().zip(&settings) {
            head[0] = hash as *const u32 as u64;
            // +34h: the high half of the word at +30h.
            head[6] = 0x19 << 32;
        }
        let mut list = [0u64; 3];
        for (entry, head) in list.iter_mut().zip(&heads) {
            *entry = head.as_ptr() as u64;
        }
        let mut director = [0u64; 0x80];
        director[COUNT / 8] = 3 << 32;
        director[LIST / 8] = list.as_ptr() as u64;
        let at = director.as_ptr() as usize;
        let (places, all) = contexts(at).expect("as expected");
        assert_eq!(places, list.map(|p| p as usize));
        assert_eq!(all.iter().map(|c| c.hash).collect::<Vec<_>>(), settings);
        assert!(all.iter().all(|c| c.flags == 0x19));

        let other = 0x3333u32;
        heads[1][0] = &other as *const u32 as u64;
        std::hint::black_box(&heads);
        assert!(contexts(at).is_err(), "no crash camera");
        director[COUNT / 8] = 1000 << 32;
        std::hint::black_box(&director);
        assert!(contexts(at).is_err(), "too many");
    }
}
