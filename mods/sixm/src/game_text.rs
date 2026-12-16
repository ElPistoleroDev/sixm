//! The game's own texts (labels), with other words: what a resource needs
//! to name an app of its own in the game's phone, or put its words in a
//! screen it borrows.
//!
//! The title keeps each loaded text as an entry `{vtable, words}`; a plain
//! text's vtable has the words getter (title+0x3756770) at slot 1. With the
//! text tables' lock held (title+0xAB444B8, taken by title+0x4B40 and given
//! back by title+0x4D9DAB0, as the title's own `DOES_TEXT_LABEL_EXIST` at
//! title+0x1CD5270 does), the entry of a label is found by
//! title+0x37580D0 (`find(&selector, label, true, null)`, selector
//! 0xFFFFFFFF00000000 for any table), and its words pointer is set to ours
//! in one aligned store. Nothing is hooked. A table loaded again (a language
//! change) brings the game's words back, so they are put back once a second.
//!
//! Found by VISE (letilav0/VISE, MIT, `core/src/text_labels.cpp`, profile
//! `1.0.2.1`); the addresses here are resolved for the same image and
//! compared before use. No code is taken from it.

use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::CString;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const EXISTS: usize = 0x1CD_5270;
const EXISTS_ENTRY: [u8; 10] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x30, 0x48, 0x8D, 0x3D];
const TEXT_LOCK: usize = 0xAB4_44B8;
const LOCK: usize = 0x4B40;
const LOCK_ENTRY: [u8; 16] = [0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x28, 0x8B, 0x69, 0x1C, 0x48];
const UNLOCK: usize = 0x4D9_DAB0;
const UNLOCK_ENTRY: [u8; 8] = [0x48, 0x8B, 0x01, 0xFF, 0x49, 0x10, 0x75, 0x2A];
const FIND: usize = 0x375_80D0;
const FIND_ENTRY: [u8; 22] = [
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x78, 0xC5, 0xF9, 0x7F, 0x74, 0x24, 0x60,
];
const GET_WORDS: usize = 0x375_6770;
const GET_WORDS_ENTRY: [u8; 8] = [0x48, 0x8B, 0x41, 0x08, 0xC5, 0xF8, 0x57, 0xC0];
/// The selector SixM asks the lookup with: any loaded table.
pub(crate) const ANY_TABLE: u64 = 0xFFFF_FFFF_0000_0000;

/// Longest words, in bytes.
pub const MOST_BYTES: usize = 255;
/// Labels with other words at once, by all resources.
const MOST_LABELS: usize = 128;
/// Bytes of words ever kept (they are never freed: an entry may still point
/// at them).
const MOST_KEPT: usize = 256 * 1024;
const KEEP_EVERY: Duration = Duration::from_secs(1);

struct Slot {
    owner: String,
    ours: usize,
    original: usize,
}

#[derive(Default)]
struct State {
    checked: Option<Result<usize, String>>,
    slots: HashMap<u32, Slot>,
    /// Words kept, by their text: one copy each, for the process.
    kept: HashMap<String, usize>,
    kept_bytes: usize,
    kept_at: Option<Instant>,
    /// Labels of our own, by their words.
    labels: HashMap<String, u32>,
    next_label: usize,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
static OFF: AtomicBool = AtomicBool::new(false);

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(State::default))
}

/// The title's base, once its code is as expected.
fn base(s: &mut State) -> Result<usize, String> {
    s.checked
        .get_or_insert_with(|| {
            let base = crate::pool::title().ok_or("not the build of the game this is for")?;
            let same = |rva: usize, want: &[u8]| {
                let mut now = vec![0u8; want.len()];
                crate::pool::copy(base + rva, &mut now) && now == want
            };
            for (what, rva, want) in [
                ("DOES_TEXT_LABEL_EXIST", EXISTS, &EXISTS_ENTRY[..]),
                ("lock", LOCK, &LOCK_ENTRY[..]),
                ("unlock", UNLOCK, &UNLOCK_ENTRY[..]),
                ("find", FIND, &FIND_ENTRY[..]),
                ("words", GET_WORDS, &GET_WORDS_ENTRY[..]),
            ] {
                if !same(rva, want) {
                    return Err(format!("the title's {what} is not as expected"));
                }
            }
            Ok(base)
        })
        .clone()
}

/// The entry the title has under `label`, of any kind; with the lock held.
///
/// # Safety
/// The text lock is held; `base` is the checked title.
unsafe fn any_entry(base: usize, label: u32) -> Option<usize> {
    unsafe { entry_as(base, label, ANY_TABLE, true) }
}

/// The entry the title's lookup gives for `label` asked with `selector` and
/// `by_hash`, as one of the game's own callers asked; with the lock held.
///
/// # Safety
/// The text lock is held; `base` is the checked title; `selector` and
/// `by_hash` are [`ANY_TABLE`] and true, or what the game itself passed.
unsafe fn entry_as(base: usize, label: u32, selector: u64, by_hash: bool) -> Option<usize> {
    let find: extern "system" fn(*mut u64, u32, bool, usize) -> usize = unsafe { std::mem::transmute(base + FIND) };
    let mut selector = selector;
    let e = find(&mut selector, label, by_hash, 0);
    (e != 0 && crate::pool::readable(e, 16)).then_some(e)
}

/// Whether entry `e` is a plain text of the title's, or one of ours.
///
/// # Safety
/// `e` came from [`any_entry`], with the lock still held.
unsafe fn plain(base: usize, e: usize) -> bool {
    let vtable = unsafe { *(e as *const usize) };
    let ours = VTABLE.load(Ordering::Acquire);
    vtable != 0
        && (vtable == ours
            || crate::pool::readable(vtable + 8, 8) && unsafe { *((vtable + 8) as *const usize) } == base + GET_WORDS)
}

/// The entry of `label`, if it is a plain text; with the lock held.
///
/// # Safety
/// The text lock is held; `base` is the checked title.
unsafe fn entry(base: usize, label: u32) -> Option<usize> {
    let e = unsafe { any_entry(base, label) }?;
    unsafe { plain(base, e) }.then_some(e)
}

thread_local! {
    /// SixM itself is looking a text up on this thread: the lookup's hook
    /// keeps no research record of it (only the game's own lookups count).
    static OURS_ASKING: Cell<bool> = const { Cell::new(false) };
}

struct Ours(bool);

impl Drop for Ours {
    fn drop(&mut self) {
        let was = self.0;
        OURS_ASKING.with(|c| c.set(was));
    }
}

/// `work` as SixM's own text lookup, which [`was_asked`] and
/// [`game_lookup`] leave out.
pub(crate) fn as_ours<R>(work: impl FnOnce() -> R) -> R {
    let _back = Ours(OURS_ASKING.with(|c| c.replace(true)));
    work()
}

/// `work` with the title's text lock held (as SixM's own lookup).
fn locked<R>(base: usize, work: impl FnOnce() -> R) -> R {
    let lock: extern "system" fn(usize) = unsafe { std::mem::transmute(base + LOCK) };
    let unlock: extern "system" fn(usize) = unsafe { std::mem::transmute(base + UNLOCK) };
    lock(base + TEXT_LOCK);
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| as_ours(work)));
    unlock(base + TEXT_LOCK);
    r.unwrap_or_else(|p| std::panic::resume_unwind(p))
}

fn words_of(e: usize) -> usize {
    // SAFETY: an entry found with the lock held, 16 bytes readable.
    unsafe { ((e + 8) as *const usize).read_volatile() }
}

fn put(e: usize, words: usize) {
    // SAFETY: as above; one aligned store, so a reader sees old or new words.
    unsafe { ((e + 8) as *mut usize).write_volatile(words) };
}

/// Words fit for a text: 1 to [`MOST_BYTES`] bytes of UTF-8, no control
/// characters.
pub fn fit(words: &str) -> Result<(), String> {
    if words.is_empty() || words.len() > MOST_BYTES {
        return Err(format!("words: 1 to {MOST_BYTES} bytes"));
    }
    if words.chars().any(char::is_control) {
        return Err("words: no control characters".into());
    }
    Ok(())
}

fn keep(s: &mut State, words: &str) -> Result<usize, String> {
    if let Some(&at) = s.kept.get(words) {
        return Ok(at);
    }
    if s.kept_bytes + words.len() + 1 > MOST_KEPT {
        return Err("no room for more words".into());
    }
    let c = CString::new(words).map_err(|_| "words: no NUL".to_owned())?;
    // Never freed: an entry of the title's may point at it after we unload.
    let at = c.into_raw() as usize;
    s.kept_bytes += words.len() + 1;
    s.kept.insert(words.to_owned(), at);
    Ok(at)
}

/// `owner` gives `label` the words `words`: whether the label is a loaded text.
pub fn set(owner: &str, label: u32, words: &str) -> Result<bool, String> {
    if OFF.load(Ordering::Acquire) {
        return Err("texts are off".into());
    }
    fit(words)?;
    with(|s| {
        let base = base(s)?;
        if let Some(slot) = s.slots.get(&label)
            && slot.owner != owner
        {
            return Err(format!("label {label:08x} is {}'s", slot.owner));
        }
        if !s.slots.contains_key(&label) && s.slots.len() >= MOST_LABELS {
            return Err(format!("at most {MOST_LABELS} labels"));
        }
        let ours = keep(s, words)?;
        let before = s.slots.get(&label).map(|slot| (slot.ours, slot.original));
        let found = locked(base, || {
            // SAFETY: the lock is held, the title checked.
            let e = unsafe { entry(base, label) }?;
            let now = words_of(e);
            // Words of ours still there: the game's own are the ones kept.
            let original = match before {
                Some((o, orig)) if now == o => orig,
                _ => now,
            };
            put(e, ours);
            Some(original)
        });
        match found {
            Some(original) => {
                s.slots.insert(label, Slot { owner: owner.to_owned(), ours, original });
                Ok(true)
            }
            None => {
                s.slots.remove(&label);
                Ok(false)
            }
        }
    })
}

/// The game's words back for `label`, if `owner` changed them.
pub fn clear(owner: &str, label: u32) -> bool {
    with(|s| {
        let Some(slot) = s.slots.get(&label).filter(|slot| slot.owner == owner) else { return false };
        let (ours, original) = (slot.ours, slot.original);
        s.slots.remove(&label);
        if let Ok(base) = base(s) {
            locked(base, || {
                // SAFETY: the lock is held, the title checked.
                if let Some(e) = unsafe { entry(base, label) }
                    && words_of(e) == ours
                {
                    put(e, original);
                }
            });
        }
        true
    })
}

/// What a stopped resource changed goes back.
pub fn release(owner: &str) {
    let labels: Vec<u32> = with(|s| s.slots.iter().filter(|(_, v)| v.owner == owner).map(|(k, _)| *k).collect());
    for label in labels {
        clear(owner, label);
    }
}

/// Every label back (before the mod unloads: our words stay in memory, but
/// nothing should keep showing them).
pub fn stop() {
    let all: Vec<(u32, String)> = with(|s| s.slots.iter().map(|(k, v)| (*k, v.owner.clone())).collect());
    for (label, owner) in all {
        clear(&owner, label);
    }
    unhook_find();
}

/// Once a second: words a reloaded table took away are put back.
pub fn tick() {
    with(|s| {
        if s.slots.is_empty() || s.kept_at.is_some_and(|at| at.elapsed() < KEEP_EVERY) {
            return;
        }
        s.kept_at = Some(Instant::now());
        let Ok(base) = base(s) else { return };
        let mut gone = Vec::new();
        locked(base, || {
            for (label, slot) in s.slots.iter_mut() {
                // SAFETY: the lock is held, the title checked.
                match unsafe { entry(base, *label) } {
                    None => gone.push(*label),
                    Some(e) => {
                        let now = words_of(e);
                        if now != slot.ours {
                            slot.original = now;
                            put(e, slot.ours);
                        }
                    }
                }
            }
        });
        for label in gone {
            s.slots.remove(&label);
        }
    });
}

/// Whether [`get`] can read texts in this build of the game.
pub fn readable() -> bool {
    with(|s| base(s).is_ok())
}

/// The bytes of the C string at `w`, if every one can be read and it ends
/// within [`MOST_BYTES`] × 4.
fn c_string(w: usize) -> Option<Vec<u8>> {
    if w == 0 || !crate::pool::readable(w, 1) {
        return None;
    }
    let mut bytes = Vec::new();
    for i in 0..=MOST_BYTES * 4 {
        if !crate::pool::readable(w + i, 1) {
            return None;
        }
        // SAFETY: checked readable.
        let b = unsafe { *((w + i) as *const u8) };
        if b == 0 {
            return Some(bytes);
        }
        bytes.push(b);
    }
    None
}

/// The words the game shows for `label` now (ours, if set).
pub fn get(label: u32) -> Option<String> {
    with(|s| {
        let base = base(s).ok()?;
        locked(base, || {
            // SAFETY: the lock is held, the title checked.
            let e = unsafe { entry(base, label) }?;
            c_string(words_of(e)).map(|b| String::from_utf8_lossy(&b).into_owned())
        })
    })
}

/// What the title's text tables hold under a label (see [`look_up`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    /// The tables can't be read in this build.
    Unreadable,
    /// No loaded table has the label: it is no text, or its table isn't
    /// loaded now.
    Missing,
    /// A plain text without words.
    Empty,
    /// A plain text's words.
    Words(String),
    /// An entry of another kind than a plain text. Its vtable, and what the
    /// vtable's second slot holds (a plain text's words getter), as offsets
    /// in the title (`None` outside it); and the words its second field
    /// points at, if they read as text.
    Other { vtable: Option<usize>, getter: Option<usize>, words: Option<String> },
}

/// What the title has under `label`, of whatever kind: to find out why a
/// label gives no words. Read only.
pub fn look_up(label: u32) -> Found {
    look_up_as(label, ANY_TABLE, true)
}

/// [`look_up`], asking the title's lookup with `selector` and `by_hash` as
/// the game itself asked it for a label ([`GameLookup::Seen`]). Only
/// values the game passed, or [`ANY_TABLE`] and true. Read only.
pub fn look_up_as(label: u32, selector: u64, by_hash: bool) -> Found {
    with(|s| {
        let Ok(base) = base(s) else { return Found::Unreadable };
        locked(base, || {
            // SAFETY: the lock is held, the title checked; the selector and
            // flag are ours or the game's own (see above).
            let Some(e) = (unsafe { entry_as(base, label, selector, by_hash) }) else { return Found::Missing };
            let bytes = c_string(words_of(e));
            // SAFETY: an entry just found, the lock still held.
            if unsafe { plain(base, e) } {
                return match bytes {
                    Some(b) if !b.is_empty() => Found::Words(String::from_utf8_lossy(&b).into_owned()),
                    _ => Found::Empty,
                };
            }
            // SAFETY: the entry's first 16 bytes were checked readable.
            let vtable = unsafe { *(e as *const usize) };
            let getter = (vtable != 0 && crate::pool::readable(vtable + 8, 8))
                // SAFETY: checked readable.
                .then(|| unsafe { *((vtable + 8) as *const usize) });
            Found::Other {
                vtable: vtable.checked_sub(base),
                getter: getter.and_then(|g| g.checked_sub(base)),
                // Only what reads as words: the field may be something else.
                words: bytes.and_then(|b| String::from_utf8(b).ok()).filter(|w| fit(w).is_ok()),
            }
        })
    })
}

/// A label as a resource names it: 8 hex digits (0x optional), or a label
/// name, hashed as the game does (joaat of the lower case).
pub fn parse_label(text: &str) -> Option<u32> {
    let t = text.trim();
    if t.is_empty() || t.len() > 96 {
        return None;
    }
    let hex = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X"));
    if let Some(h) = hex {
        return u32::from_str_radix(h, 16).ok().filter(|&v| v != 0);
    }
    if t.len() == 8 && t.chars().all(|c| c.is_ascii_hexdigit()) {
        return u32::from_str_radix(t, 16).ok().filter(|&v| v != 0);
    }
    t.chars().all(|c| c.is_ascii_alphanumeric() || c == '_').then(|| joaat(t))
}

pub fn joaat(text: &str) -> u32 {
    let mut h: u32 = 0;
    for b in text.bytes() {
        h = h.wrapping_add(u32::from(b.to_ascii_lowercase()));
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}


// ---- labels of our own ------------------------------------------------
//
// The title's text lookup (`find`, title+0x37580D0) is hooked at its entry:
// a hash in our range ("SXM" + 1 ..) that a resource asked for is answered
// with an entry of ours, `{vtable, words}`, before the title looks. The
// vtable's code and the entries live in memory that is never freed, so a
// text the title still holds after the mod unloads stays readable. A hash
// the title has a text under is never used.

const OURS_FIRST: u32 = 0x5358_4D01;
const OURS_MOST: usize = 256;
/// What the lookup tells its caller about the table an entry of ours is in.
const OURS_TABLE: u64 = 0xFFFF_FFFE_A5B6_7FD4;
static OUR_HASH: [AtomicU32; OURS_MOST] = [const { AtomicU32::new(0) }; OURS_MOST];
static OUR_ENTRY: [AtomicUsize; OURS_MOST] = [const { AtomicUsize::new(0) }; OURS_MOST];
static FIND_TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);
static FIND_UNDO: Mutex<Option<crate::entry_hook::Hooked>> = Mutex::new(None);
static VTABLE: AtomicUsize = AtomicUsize::new(0);

const FIND_HOOK: crate::entry_hook::Entry =
    crate::entry_hook::Entry { what: "text find", rva: FIND, bytes: &FIND_ENTRY, moved: 16 };

/// `get(self, _, record)`: the words to record+0x18, true; `false` without.
pub(crate) const GET_CODE: [u8; 19] = [
    0x48, 0x8B, 0x41, 0x08, // mov rax, [rcx+8]
    0x48, 0x85, 0xC0, // test rax, rax
    0x74, 0x07, // jz none
    0x49, 0x89, 0x40, 0x18, // mov [r8+18h], rax
    0xB0, 0x01, // mov al, 1
    0xC3, // ret
    0x31, 0xC0, // none: xor eax, eax
    0xC3,
];
const OTHER_CODE: [u8; 3] = [0x31, 0xC0, 0xC3];

/// Research: labels the game looked up (`gametext asked`).
static ASKED: [AtomicU32; 256] = [const { AtomicU32::new(0) }; 256];
static ASK_LOG: AtomicBool = AtomicBool::new(false);

fn asked(hash: u32) {
    if !ASK_LOG.load(Ordering::Relaxed) || hash == 0 {
        return;
    }
    for slot in &ASKED {
        match slot.compare_exchange(0, hash, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return,
            Err(h) if h == hash => return,
            Err(_) => {}
        }
    }
}

/// Whether the game looked `hash` up since `gametext asked on`, and how many
/// labels are kept; `None` while that is off.
pub fn was_asked(hash: u32) -> Option<(bool, usize)> {
    if !ASK_LOG.load(Ordering::Acquire) {
        return None;
    }
    let kept: Vec<u32> = ASKED.iter().map(|s| s.load(Ordering::Acquire)).filter(|&h| h != 0).collect();
    Some((kept.contains(&hash), kept.len()))
}

// ---- the game's own lookups of watched labels --------------------------
//
// A label SixM wants words for (a street's, from `map.location`) is watched:
// when the game itself looks it up, the hook keeps what the game passed
// (the selector its first argument points at, the flag, whether it gave an
// out slot) and what it got back (an entry or none, of which kind, and its
// words). So SixM can ask the lookup the same way, or use the words the
// game got. SixM's own lookups are left out ([`as_ours`]).

const MOST_WATCHED: usize = 16;
static WATCH_HASH: [AtomicU32; MOST_WATCHED] = [const { AtomicU32::new(0) }; MOST_WATCHED];
static WATCH_SELECTOR: [AtomicU64; MOST_WATCHED] = [const { AtomicU64::new(0) }; MOST_WATCHED];
static WATCH_FLAGS: [AtomicU32; MOST_WATCHED] = [const { AtomicU32::new(0) }; MOST_WATCHED];
static WATCH_TIMES: [AtomicU32; MOST_WATCHED] = [const { AtomicU32::new(0) }; MOST_WATCHED];
static WATCH_NEXT: AtomicUsize = AtomicUsize::new(0);
/// The words the game's lookup gave a watched label, by label.
static WATCH_WORDS: Mutex<Option<HashMap<u32, String>>> = Mutex::new(None);
/// The checked title, for the hook (which must not take [`STATE`]).
static TITLE: AtomicUsize = AtomicUsize::new(0);

const BY_HASH: u32 = 1;
const OUT_GIVEN: u32 = 2;
const HIT: u32 = 4;
const PLAIN: u32 = 8;

/// Research (`location`, `gametext asked on`): every selector the game's
/// lookups pass, how often, and one label asked with it.
static RECORD: AtomicBool = AtomicBool::new(false);
const MOST_SELECTORS: usize = 16;
static SEL_USED: [AtomicBool; MOST_SELECTORS] = [const { AtomicBool::new(false) }; MOST_SELECTORS];
static SEL_VALUE: [AtomicU64; MOST_SELECTORS] = [const { AtomicU64::new(0) }; MOST_SELECTORS];
static SEL_TIMES: [AtomicU32; MOST_SELECTORS] = [const { AtomicU32::new(0) }; MOST_SELECTORS];
static SEL_NOT_BY_HASH: [AtomicU32; MOST_SELECTORS] = [const { AtomicU32::new(0) }; MOST_SELECTORS];
static SEL_SAMPLE: [AtomicU32; MOST_SELECTORS] = [const { AtomicU32::new(0) }; MOST_SELECTORS];

/// What the game's own lookup of a watched label passed and got.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    /// The value the lookup's first argument pointed at.
    pub selector: u64,
    pub by_hash: bool,
    /// Whether it gave the lookup's fourth argument (an out slot).
    pub out_given: bool,
    /// Whether the lookup gave an entry.
    pub hit: bool,
    /// Whether that entry is a plain text.
    pub plain: bool,
    /// The words that entry held then, if they read as text.
    pub words: Option<String>,
    /// How often the game looked it up while watched.
    pub times: u32,
}

/// Whether the game itself looked a label up while SixM watched it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GameLookup {
    /// Not watched: this build's lookup can't be hooked, or the label was
    /// never given to [`watch`] (or was pushed out by newer ones).
    NotWatched,
    /// Watched, not looked up by the game since.
    NotYet,
    Seen(Seen),
}

fn watched(hash: u32) -> Option<usize> {
    if hash == 0 {
        return None;
    }
    WATCH_HASH.iter().position(|h| h.load(Ordering::Acquire) == hash)
}

/// Keeps what the game's own lookups of `label` pass and get from now on.
/// False if the lookup can't be hooked in this build.
pub fn watch(label: u32) -> bool {
    if label == 0 || OFF.load(Ordering::Acquire) {
        return false;
    }
    if with(|s| ours_ready(s).is_err()) {
        return false;
    }
    if watched(label).is_some() {
        return true;
    }
    let i = WATCH_NEXT.fetch_add(1, Ordering::AcqRel) % MOST_WATCHED;
    let old = WATCH_HASH[i].swap(0, Ordering::AcqRel);
    WATCH_FLAGS[i].store(0, Ordering::Release);
    WATCH_TIMES[i].store(0, Ordering::Release);
    WATCH_SELECTOR[i].store(0, Ordering::Release);
    if let Some(words) = WATCH_WORDS.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        words.remove(&old);
        words.remove(&label);
    }
    WATCH_HASH[i].store(label, Ordering::Release);
    true
}

/// What the game's own lookup of `label` passed and got, if it was watched.
pub fn game_lookup(label: u32) -> GameLookup {
    let Some(i) = watched(label) else { return GameLookup::NotWatched };
    let times = WATCH_TIMES[i].load(Ordering::Acquire);
    if times == 0 {
        return GameLookup::NotYet;
    }
    let flags = WATCH_FLAGS[i].load(Ordering::Acquire);
    let words = WATCH_WORDS.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|w| w.get(&label).cloned());
    GameLookup::Seen(Seen {
        selector: WATCH_SELECTOR[i].load(Ordering::Acquire),
        by_hash: flags & BY_HASH != 0,
        out_given: flags & OUT_GIVEN != 0,
        hit: flags & HIT != 0,
        plain: flags & PLAIN != 0,
        words,
        times,
    })
}

/// Research on: the selectors the game's lookups pass are counted (and
/// the hook is put in). False if it can't be.
pub fn research() -> bool {
    if with(|s| ours_ready(s).is_err()) {
        return false;
    }
    RECORD.store(true, Ordering::Release);
    true
}

/// The selectors the game's lookups passed since [`research`]: the value,
/// how often, how often without `by_hash`, and one label asked with it.
pub fn selectors() -> Vec<(u64, u32, u32, u32)> {
    (0..MOST_SELECTORS)
        .filter(|&i| SEL_USED[i].load(Ordering::Acquire) && SEL_TIMES[i].load(Ordering::Acquire) > 0)
        .map(|i| {
            (
                SEL_VALUE[i].load(Ordering::Acquire),
                SEL_TIMES[i].load(Ordering::Acquire),
                SEL_NOT_BY_HASH[i].load(Ordering::Acquire),
                SEL_SAMPLE[i].load(Ordering::Acquire),
            )
        })
        .collect()
}

fn count_selector(selector: u64, by_hash: bool, hash: u32) {
    for i in 0..MOST_SELECTORS {
        if !SEL_USED[i].load(Ordering::Acquire) {
            if SEL_USED[i].compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                SEL_VALUE[i].store(selector, Ordering::Release);
                SEL_SAMPLE[i].store(hash, Ordering::Release);
            } else {
                continue;
            }
        } else if SEL_VALUE[i].load(Ordering::Acquire) != selector {
            continue;
        }
        SEL_TIMES[i].fetch_add(1, Ordering::AcqRel);
        if !by_hash {
            SEL_NOT_BY_HASH[i].fetch_add(1, Ordering::AcqRel);
        }
        return;
    }
}

/// 8 bytes at `at`, if they can be read.
fn read_u64(at: usize) -> Option<u64> {
    let mut b = [0u8; 8];
    crate::pool::copy(at, &mut b).then(|| u64::from_le_bytes(b))
}

/// Notes what the game's lookup of watched slot `i` passed and got.
fn note(i: usize, hash: u32, selector: u64, by_hash: bool, out_given: bool, e: usize) {
    let mut flags = (if by_hash { BY_HASH } else { 0 }) | (if out_given { OUT_GIVEN } else { 0 });
    let mut words = None;
    if e != 0
        && let (Some(vtable), Some(field)) = (read_u64(e), read_u64(e + 8))
    {
        flags |= HIT;
        let (vtable, field) = (vtable as usize, field as usize);
        let title = TITLE.load(Ordering::Acquire);
        let ours = VTABLE.load(Ordering::Acquire);
        let getter = if vtable == 0 { None } else { read_u64(vtable + 8) };
        if vtable != 0 && (vtable == ours || title != 0 && getter == Some((title + GET_WORDS) as u64)) {
            flags |= PLAIN;
        }
        words = c_string(field).and_then(|b| String::from_utf8(b).ok()).filter(|w| fit(w).is_ok());
    }
    if WATCH_HASH[i].load(Ordering::Acquire) != hash {
        return;
    }
    WATCH_SELECTOR[i].store(selector, Ordering::Release);
    WATCH_FLAGS[i].store(flags, Ordering::Release);
    WATCH_TIMES[i].fetch_add(1, Ordering::AcqRel);
    // Never wait in the game's thread: a missed note is taken next time.
    if let Ok(mut g) = WATCH_WORDS.try_lock() {
        let map = g.get_or_insert_with(HashMap::new);
        match words {
            Some(w) => {
                if map.len() < MOST_WATCHED * 2 || map.contains_key(&hash) {
                    map.insert(hash, w);
                }
            }
            None => {
                map.remove(&hash);
            }
        }
    }
}

extern "system" fn on_find(table: usize, hash: u32, exact: u8, found: usize) -> usize {
    // SixM's own lookups are no evidence of what the game asks for.
    let game = !OURS_ASKING.with(Cell::get);
    let slot = if game { watched(hash) } else { None };
    let research = game && RECORD.load(Ordering::Relaxed);
    if game {
        asked(hash);
    }
    // Read before the call: the lookup may write a table back through it.
    let selector = if (slot.is_some() || research) && table != 0 { read_u64(table) } else { None };
    let i = hash.wrapping_sub(OURS_FIRST) as usize;
    if i < OURS_MOST && OUR_HASH[i].load(Ordering::Acquire) == hash {
        let e = OUR_ENTRY[i].load(Ordering::Acquire);
        if e != 0 {
            for at in [table, found] {
                if at != 0 {
                    // SAFETY: the caller's out slot for the table.
                    unsafe { (at as *mut u64).write_unaligned(OURS_TABLE) };
                }
            }
            return e;
        }
    }
    // SAFETY: set before the entry was changed.
    let go: extern "system" fn(usize, u32, u8, usize) -> usize =
        unsafe { std::mem::transmute(FIND_TRAMPOLINE.load(Ordering::Acquire)) };
    let e = go(table, hash, exact, found);
    if let Some(selector) = selector {
        if research {
            count_selector(selector, exact != 0, hash);
        }
        if let Some(i) = slot {
            note(i, hash, selector, exact != 0, found != 0, e);
        }
    }
    e
}

/// The vtable's page (code and table) and the lookup's hook, once.
fn ours_ready(s: &mut State) -> Result<usize, String> {
    let base = base(s)?;
    // The list menus check this entry's bytes once: let them see it
    // unpatched, or race and resource menus stay off for the session.
    let _ = crate::list_menu::supported();
    if VTABLE.load(Ordering::Acquire) != 0 {
        return Ok(base);
    }
    let page = crate::entry_hook::page().ok_or("no memory for texts")?;
    let (get, other, table) = (page, page + 32, page + 64);
    // SAFETY: our own fresh page, never freed.
    unsafe {
        std::ptr::copy_nonoverlapping(GET_CODE.as_ptr(), get as *mut u8, GET_CODE.len());
        std::ptr::copy_nonoverlapping(OTHER_CODE.as_ptr(), other as *mut u8, OTHER_CODE.len());
        for slot in 0..6 {
            ((table + slot * 8) as *mut usize).write(if slot == 1 { get } else { other });
        }
    }
    crate::entry_hook::flush(page, 64);
    TITLE.store(base, Ordering::Release);
    let ready = crate::entry_hook::prepare(base, &[(&FIND_HOOK, on_find as *const () as usize)])?;
    FIND_TRAMPOLINE.store(ready.trampolines[0], Ordering::Release);
    let hooked = crate::entry_hook::commit(ready)?;
    *FIND_UNDO.lock().unwrap_or_else(|e| e.into_inner()) = Some(hooked);
    VTABLE.store(table, Ordering::Release);
    Ok(base)
}

/// A label of our own with `words`: the same words, the same label. It
/// keeps its words for the session.
pub fn label(words: &str) -> Result<u32, String> {
    if OFF.load(Ordering::Acquire) {
        return Err("texts are off".into());
    }
    fit(words)?;
    with(|s| {
        if let Some(&h) = s.labels.get(words) {
            return Ok(h);
        }
        let base = ours_ready(s)?;
        let vtable = VTABLE.load(Ordering::Acquire);
        while s.next_label < OURS_MOST {
            let i = s.next_label;
            s.next_label += 1;
            let hash = OURS_FIRST + i as u32;
            // Not served yet, so this asks the title alone.
            let taken = locked(base, || {
                // SAFETY: the title's lookup (checked), with its lock held.
                let find: extern "system" fn(*mut u64, u32, bool, usize) -> usize =
                    unsafe { std::mem::transmute(base + FIND) };
                let mut selector = ANY_TABLE;
                find(&mut selector, hash, true, 0) != 0
            });
            if taken {
                continue;
            }
            let words_at = keep(s, words)?;
            let entry = Box::leak(Box::new([vtable, words_at])) as *mut [usize; 2] as usize;
            OUR_ENTRY[i].store(entry, Ordering::Release);
            OUR_HASH[i].store(hash, Ordering::Release);
            s.labels.insert(words.to_owned(), hash);
            return Ok(hash);
        }
        Err(format!("at most {OURS_MOST} labels of our own"))
    })
}

/// The lookup as it was (before the mod unloads); our entries stay.
fn unhook_find() {
    if let Some(h) = FIND_UNDO.lock().unwrap_or_else(|e| e.into_inner()).take() {
        crate::entry_hook::restore(&h);
    }
}

/// `mod sixm gametext get|set|clear <label> [words]`.
pub fn command(args: &[&str]) -> Result<String, String> {
    match args {
        ["get", label] => {
            let l = parse_label(label).ok_or("label: 8 hex digits or a name")?;
            Ok(match get(l) {
                Some(w) => format!("text {l:08x}: {w}"),
                None => format!("text {l:08x}: not a loaded text"),
            })
        }
        ["set", label, words @ ..] if !words.is_empty() => {
            let l = parse_label(label).ok_or("label: 8 hex digits or a name")?;
            let words = words.join(" ");
            Ok(if set("console", l, &words)? { format!("text {l:08x} set") } else { format!("text {l:08x}: not a loaded text") })
        }
        ["clear", label] => {
            let l = parse_label(label).ok_or("label: 8 hex digits or a name")?;
            Ok(if clear("console", l) { format!("text {l:08x}: the game's words again") } else { format!("text {l:08x}: not set by the console") })
        }
        ["asked", "on"] => {
            with(|s| ours_ready(s).map(|_| ()))?;
            RECORD.store(true, Ordering::Release);
            for s in &ASKED {
                s.store(0, Ordering::Release);
            }
            ASK_LOG.store(true, Ordering::Release);
            Ok("game text: labels the game looks up are kept (asked list)".into())
        }
        ["asked", "off"] => {
            ASK_LOG.store(false, Ordering::Release);
            Ok("game text: labels no longer kept".into())
        }
        ["asked", "list"] => {
            let hashes: Vec<u32> = ASKED.iter().map(|s| s.load(Ordering::Acquire)).filter(|&h| h != 0).collect();
            let words: Vec<String> = hashes.iter().map(|&h| format!("{h:08x}={}", get(h).unwrap_or_else(|| "?".into()))).collect();
            Ok(format!("game text: {} labels asked: {}", hashes.len(), words.join(" | ")))
        }
        [] | ["status"] => Ok(with(|s| {
            format!(
                "game text: {} | {} labels set | {} bytes kept",
                match base(s) { Ok(_) => "ready".to_owned(), Err(e) => e },
                s.slots.len(),
                s.kept_bytes
            )
        })),
        _ => Err("gametext [status|get <label>|set <label> <words>|clear <label>|asked on|off|list]".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_are_hex_or_names() {
        assert_eq!(parse_label("0x3E223E66"), Some(0x3E22_3E66));
        assert_eq!(parse_label("3e223e66"), Some(0x3E22_3E66));
        assert_eq!(parse_label("0x0"), None);
        assert_eq!(parse_label(""), None);
        assert_eq!(parse_label("has space"), None);
        assert_eq!(parse_label("INPUT_PHONE"), Some(joaat("input_phone")));
    }

    #[test]
    fn joaat_is_the_games() {
        // Known: joaat("adder") = 0xB779A091.
        assert_eq!(joaat("adder"), 0xB779_A091);
        assert_eq!(joaat("ADDER"), 0xB779_A091);
    }

    #[test]
    fn words_must_fit() {
        assert!(fit("Taxi").is_ok());
        assert!(fit("Ünïcödé €").is_ok());
        assert!(fit("").is_err());
        assert!(fit(&"x".repeat(256)).is_err());
        assert!(fit("a\nb").is_err());
    }

    #[test]
    fn words_are_kept_once() {
        let mut s = State::default();
        let a = keep(&mut s, "Ober").unwrap();
        let b = keep(&mut s, "Ober").unwrap();
        assert_eq!(a, b);
        assert_eq!(s.kept_bytes, 5);
    }
}
