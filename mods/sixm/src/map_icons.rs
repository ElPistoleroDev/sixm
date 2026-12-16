//! Keeps kinds of the game's own map icons, or all of them, off this
//! player's map, for a client script (`map.hide_icons`): online only, until
//! the resource gives them back or stops.
//!
//! A kind is the picture: the sprite on the blip (+128h, its hash at +8). The
//! style is no key: the game puts one on different places
//! (`blip_style_store_priority` is on electronics shops and tattoo shops).
//!
//! The blip alone can't be taken off: these icons come from the title's list
//! of map-icon records, which makes a removed blip again (see
//! `mods/larp-freemode/src/markers.rs`). A record says which icon it is by an
//! id, and its blip has the same id at +C8h. So the blips with a listed
//! picture give the ids, the records with those ids get their "shown" bytes
//! cleared, and those blips are marked for removal.
//!
//! An id can have several blips with different pictures. Such an id is left
//! alone, or its other icons would go too (with all of them asked for, there
//! is no other picture). Left alone as well: an icon no
//! record has the id of (so not one of these), a blip sixm made for itself or a
//! script, the player's own, one the player's waypoint seems to be on, and the
//! story's mission markers, which `roam` hides itself. So "all" is every icon
//! of the title's map-icon records, and nothing a script or sixm made. With
//! "all", a record goes even when its blip wasn't in the pool in that pass.
//!
//! A blip with no id, or an id no record has, is the title's scripts' or
//! ours: it is left, as taking a script's blip from under it is not known to
//! be safe. [`survey`] (`mapicons` in F9) lists what is still on the map.
//!
//! The pool is read [`STEP`] slots a frame and the records once a pass, at
//! most once a second. Layouts are one build's: nothing is done on another.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::markers as title;

/// The most sprites a resource lists.
pub(crate) const MAX_SPRITES: usize = 32;
/// Pool slots read a frame.
const STEP: usize = 64;
/// The least time from one pass over the pool to the next.
const AGAIN: Duration = Duration::from_secs(1);
/// The player's own blip's id: joaat("blip_player").
const PLAYER: u32 = 0xE0C5_9962;
/// Seen only on the two icons a player's waypoint was on (2026-12). What it
/// means isn't confirmed, so it only ever keeps an icon on the map.
const WAYPOINT_ON_IT: u32 = 0x3900_F5CF;

/// In a blip's slot, as `blipstyle list` reads them (`race.rs`).
const APPLIED_COUNT_AT: usize = 0x44;
const APPLIED_AT: usize = 0x48;
const STYLE_AT: usize = 0x88;
const POS_AT: usize = 0xD0;
const SPRITE_AT: usize = 0x128;
const HANDLE_AT: usize = 0x140;
const INDEX_AT: usize = 0x144;

/// What to keep off the map: every icon of the game's, or these pictures.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Want {
    pub(crate) all: bool,
    /// Sprite hashes, sorted, each once (none when `all`).
    pub(crate) sprites: Vec<u32>,
}

impl Want {
    pub(crate) fn all() -> Self {
        Self { all: true, sprites: Vec::new() }
    }

    pub(crate) fn sprites(mut sprites: Vec<u32>) -> Self {
        sprites.sort_unstable();
        sprites.dedup();
        Self { all: false, sprites }
    }

    pub(crate) fn is_empty(&self) -> bool {
        !self.all && self.sprites.is_empty()
    }

    /// Together with another resource's.
    pub(crate) fn join(self, other: &Self) -> Self {
        if self.all || other.all {
            return Self::all();
        }
        Self::sprites(self.sprites.into_iter().chain(other.sprites.iter().copied()).collect())
    }
}

/// Handles of the blips sixm made, for itself or a script.
static MADE: Mutex<Option<HashSet<i32>>> = Mutex::new(None);

/// Notes a blip sixm made: never hidden.
pub(crate) fn made(handle: i32) {
    let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
    made.get_or_insert_default().insert(handle);
}

/// Whether the title is the build whose icons can be hidden.
pub(crate) fn supported() -> bool {
    title::base() > 1
}

/// Where the title keeps its icons.
struct Places {
    /// The address of the pointer to the blip pool.
    pool: usize,
    /// The record lists: the address of the head, the next link in a record.
    lists: [(usize, usize); 2],
}

impl Places {
    fn of(base: usize) -> Self {
        Self {
            pool: base + title::BLIP_POOL,
            lists: title::ICON_LISTS.map(|(head, next)| (base + head, next)),
        }
    }
}

/// Runs `f` under the lock the title's natives take.
fn locked<R>(base: usize, f: impl FnOnce() -> R) -> R {
    // SAFETY: the lock's functions in the build `title::base` found.
    unsafe {
        let lock: extern "system" fn(usize) = std::mem::transmute(base + title::LOCK);
        let unlock: extern "system" fn(usize) = std::mem::transmute(base + title::UNLOCK);
        lock(base + title::NATIVE_LOCK);
        let r = f();
        unlock(base + title::NATIVE_LOCK);
        r
    }
}

fn read<T: Copy>(at: usize) -> T {
    // SAFETY: a field of the title's own structures, read under its lock.
    unsafe { (at as *const T).read_unaligned() }
}

/// A word behind a pointer of a blip, or 0.
fn word(at: usize) -> u32 {
    let mut b = [0; 4];
    if crate::pool::copy(at, &mut b) { u32::from_le_bytes(b) } else { 0 }
}

#[derive(Clone, Copy)]
struct Pool {
    items: usize,
    size: usize,
    slots: usize,
    flags: usize,
    mask: u32,
}

impl Pool {
    fn open(at: usize) -> Option<Self> {
        let pool: usize = read(at);
        if pool == 0 {
            return None;
        }
        let p = Self {
            items: read(pool),
            size: read::<u32>(pool + 8) as usize,
            slots: read::<u32>(pool + 0xC) as usize,
            flags: read(pool + 0x28),
            mask: read(pool + 0x30),
        };
        let fits = p.items != 0 && p.flags != 0;
        (fits && (0x14C..=0x1000).contains(&p.size) && (1..=8192).contains(&p.slots)).then_some(p)
    }

    /// The blip in slot `i`: its address and handle.
    fn blip(&self, i: usize) -> Option<(usize, i32)> {
        if i >= self.slots || self.mask & !read::<u32>(self.flags + 4 * i) != 0 {
            return None;
        }
        let at = self.items + self.size * i;
        let handle: i32 = read(at + HANDLE_AT);
        // A live slot names itself: its index at +144h and in its handle.
        let itself = read::<u32>(at + INDEX_AT) as usize == i && (handle as u32 >> 8) as usize == i;
        (handle != 0 && itself).then_some((at, handle))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Look {
    /// A picture to hide.
    Listed,
    /// Another picture.
    Other,
    /// Not to be touched now, whatever its picture.
    Kept,
}

/// What the blip at `at` is, and the id it shares with its record.
fn look(at: usize, handle: i32, want: &Want, made: &HashSet<i32>) -> Option<(u32, Look)> {
    let id: u32 = read(at + title::BLIP_MARKER_AT);
    if id == 0 {
        return None;
    }
    if id == PLAYER || made.contains(&handle) {
        return Some((id, Look::Kept));
    }
    let sprite: usize = read(at + SPRITE_AT);
    if !want.all && (sprite == 0 || !want.sprites.contains(&word(sprite + 8))) {
        return Some((id, Look::Other));
    }
    let applied: usize = read(at + APPLIED_AT);
    let count = read::<u32>(at + APPLIED_COUNT_AT).min(8) as usize;
    let waypoint = applied != 0 && (0..count).any(|k| word(applied + 4 * k) == WAYPOINT_ON_IT);
    Some((id, if waypoint { Look::Kept } else { Look::Listed }))
}

/// Each map-icon record and its id.
fn records(lists: &[(usize, usize); 2], mut f: impl FnMut(usize, u32)) {
    for &(head, next) in lists {
        let mut record: usize = read(head);
        let mut steps = 0;
        while record != 0 && steps < 20_000 {
            let definition: usize = read(record);
            if definition != 0 {
                f(record, read(definition));
            }
            record = read(record + next);
            steps += 1;
        }
    }
}

/// `mapicons [n]` in F9: every blip now in the pool, in groups of why it is
/// there and what it looks like, the biggest first, for finding which of the
/// game's icons `"all"` doesn't take and where they come from.
pub(crate) fn survey(most: usize) -> Result<String, String> {
    let base = title::base();
    if base <= 1 {
        return Err("map icons: not the build whose icons can be read".into());
    }
    locked(base, || survey_in(&Places::of(base), most))
}

/// A blip of the survey: why it is there, its sprite and style.
type Kind = (&'static str, u32, u32);

fn survey_in(places: &Places, most: usize) -> Result<String, String> {
    let pool = Pool::open(places.pool).ok_or("map icons: no blip pool, or it looks wrong")?;
    // Each record id, and whether any record with it is shown.
    let mut ids: HashMap<u32, bool> = HashMap::new();
    let (mut count, mut shown) = (0usize, 0usize);
    records(&places.lists, |record, id| {
        let on = read::<u16>(record + title::ICON_SHOWN_AT) != 0;
        count += 1;
        shown += usize::from(on);
        *ids.entry(id).or_default() |= on;
    });
    let made = MADE.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default();
    // Per kind: how many, and one of them (handle, id, x, y).
    let mut kinds: HashMap<Kind, (usize, i32, u32, f32, f32)> = HashMap::new();
    let mut blips = 0usize;
    for i in 0..pool.slots {
        let Some((at, handle)) = pool.blip(i) else { continue };
        blips += 1;
        let id: u32 = read(at + title::BLIP_MARKER_AT);
        let sprite_at: usize = read(at + SPRITE_AT);
        let sprite = if sprite_at == 0 { 0 } else { word(sprite_at + 8) };
        let style: u32 = read(at + STYLE_AT);
        let applied: usize = read(at + APPLIED_AT);
        let n = read::<u32>(at + APPLIED_COUNT_AT).min(8) as usize;
        let waypoint = applied != 0 && (0..n).any(|k| word(applied + 4 * k) == WAYPOINT_ON_IT);
        let why = if read::<u8>(at + title::BLIP_REMOVE_AT) != 0 {
            "going (taken off)"
        } else if id == PLAYER {
            "the player's"
        } else if made.contains(&handle) {
            "sixm's or a script's (kept)"
        } else if waypoint {
            "waypoint on it (kept)"
        } else if id == 0 {
            "no id (not from a record: kept)"
        } else if title::MARKERS.contains(&id) {
            "story mission marker (roam)"
        } else {
            match ids.get(&id) {
                None => "id with no record (not from a record: kept)",
                Some(false) => "record hidden, blip still there",
                Some(true) => "record shown (not hidden yet)",
            }
        };
        let (x, y): (f32, f32) = (read(at + POS_AT), read(at + POS_AT + 4));
        let e = kinds.entry((why, sprite, style)).or_insert((0, handle, id, x, y));
        e.0 += 1;
    }
    let mut kinds: Vec<(Kind, (usize, i32, u32, f32, f32))> = kinds.into_iter().collect();
    kinds.sort_by(|a, b| b.1.0.cmp(&a.1.0).then(a.0.cmp(&b.0)));
    let total = kinds.len();
    let lines: Vec<String> = kinds
        .into_iter()
        .take(most)
        .map(|((why, sprite, style), (n, handle, id, x, y))| {
            format!("{n}x {why}: sprite {sprite:08X} style {style:08X} (one: {handle:#x} id {id:08X} at {x:.0},{y:.0})")
        })
        .collect();
    Ok(format!(
        "Map icons: {blips} blips in {total} kinds, {count} records ({shown} shown), {} ids; biggest kinds:\n{}",
        ids.len(),
        lines.join("\n")
    ))
}

#[derive(Default)]
pub(crate) struct MapIcons {
    /// What to hide, of all resources.
    want: Want,
    /// The next slot to read, and when the last pass ended.
    at: usize,
    passed: Option<Instant>,
    /// This pass: the ids with a listed picture, with another one, those not
    /// to touch now, and the slots and handles to take off.
    listed: HashSet<u32>,
    others: HashSet<u32>,
    kept: HashSet<u32>,
    found: Vec<(usize, i32)>,
    /// Ids seen with a listed picture and another: left alone from then on.
    mixed: HashSet<u32>,
    /// Ids whose records are switched off.
    hidden: HashSet<u32>,
    /// What those records' "shown" bytes were, by record.
    were: HashMap<usize, (u32, u16)>,
    blips: u32,
}

impl MapIcons {
    /// Each frame: what to hide now (nothing: all come back).
    pub(crate) fn tick(&mut self, want: Want) {
        if want != self.want {
            self.clear();
            self.want = want;
        }
        let waits = self.at == 0 && self.passed.is_some_and(|t| t.elapsed() < AGAIN);
        if self.want.is_empty() || waits {
            return;
        }
        let base = title::base();
        if base > 1 {
            locked(base, || self.step(&Places::of(base)));
        }
    }

    /// Gives every icon back.
    pub(crate) fn clear(&mut self) {
        if !self.were.is_empty() {
            // Found, or nothing would have been hidden.
            let base = title::base();
            locked(base, || self.give_back(&Places::of(base), |_| true));
        }
        *self = Self::default();
    }

    pub(crate) fn report(&self) -> String {
        format!(
            "Map icons: {} to hide | {} ids hidden ({} records) | {} blips taken off | {} ids left alone (other icons share them)",
            if self.want.all { "all".to_owned() } else { format!("{} kinds", self.want.sprites.len()) },
            self.hidden.len(),
            self.were.len(),
            self.blips,
            self.mixed.len()
        )
    }

    /// Reads the next slots; after the last, hides what was found.
    fn step(&mut self, places: &Places) {
        let Some(pool) = Pool::open(places.pool) else { return };
        let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
        let made = made.get_or_insert_default();
        let end = (self.at + STEP).min(pool.slots);
        for i in self.at..end {
            let Some((at, handle)) = pool.blip(i) else { continue };
            match look(at, handle, &self.want, made) {
                Some((id, Look::Listed)) => {
                    self.listed.insert(id);
                    self.found.push((i, handle));
                }
                Some((id, Look::Kept)) => {
                    self.kept.insert(id);
                }
                Some((id, Look::Other)) => {
                    self.others.insert(id);
                }
                None => {}
            }
        }
        self.at = end;
        if end < pool.slots {
            return;
        }
        self.finish(places, pool, made);
        // Handles the game took back are nobody's.
        made.retain(|&h| pool.blip((h as u32 >> 8) as usize).is_some_and(|(_, now)| now == h));
        self.at = 0;
        self.passed = Some(Instant::now());
    }

    fn finish(&mut self, places: &Places, pool: Pool, made: &HashSet<i32>) {
        let listed = std::mem::take(&mut self.listed);
        let kept = std::mem::take(&mut self.kept);
        let others = std::mem::take(&mut self.others);
        let hidden = &self.hidden;
        self.mixed
            .extend(others.into_iter().filter(|id| listed.contains(id) || hidden.contains(id)));
        let alone = |id: &u32, mixed: &HashSet<u32>| kept.contains(id) || mixed.contains(id);
        let back: HashSet<u32> =
            self.hidden.iter().copied().filter(|id| alone(id, &self.mixed)).collect();
        if !back.is_empty() {
            self.give_back(places, |id| back.contains(&id));
            self.hidden.retain(|id| !back.contains(id));
        }
        let ids: HashSet<u32> = listed
            .into_iter()
            .filter(|id| !alone(id, &self.mixed) && !title::MARKERS.contains(id))
            .chain(self.hidden.iter().copied())
            .collect();
        // With all of them asked for, every record goes, also one whose blip
        // wasn't in the pool during this pass (the title makes some later).
        let all = self.want.all;
        let mixed = &self.mixed;
        let every = |id: u32| {
            let ours = id == 0 || id == PLAYER || title::MARKERS.contains(&id);
            all && !ours && !kept.contains(&id) && !mixed.contains(&id)
        };
        let (hidden, were) = (&mut self.hidden, &mut self.were);
        records(&places.lists, |record, id| {
            if !ids.contains(&id) && !every(id) {
                return;
            }
            hidden.insert(id);
            let at = record + title::ICON_SHOWN_AT;
            let shown: u16 = read(at);
            if shown != 0 {
                were.insert(record, (id, shown));
                // SAFETY: as `markers::hide`, under the title's lock.
                unsafe { (at as *mut u16).write_unaligned(0) };
            }
        });
        for (slot, handle) in std::mem::take(&mut self.found) {
            // Frames went by since it was read: the same blip, as it was?
            let Some((at, now)) = pool.blip(slot) else { continue };
            let Some((id, Look::Listed)) = look(at, now, &self.want, made) else { continue };
            let remove = at + title::BLIP_REMOVE_AT;
            if now == handle && self.hidden.contains(&id) && read::<u8>(remove) == 0 {
                // SAFETY: as `markers::hide`, under the title's lock.
                unsafe { (remove as *mut u8).write(1) };
                self.blips = self.blips.saturating_add(1);
            }
        }
    }

    /// Puts back the "shown" bytes of the records still there whose id is
    /// `of` those: the title makes their blips again.
    fn give_back(&mut self, places: &Places, of: impl Fn(u32) -> bool) {
        let were = &mut self.were;
        records(&places.lists, |record, id| {
            let Some(&(was, shown)) = were.get(&record) else { return };
            let at = record + title::ICON_SHOWN_AT;
            if was == id && of(id) && read::<u16>(at) == 0 {
                // SAFETY: as `markers::hide`, under the title's lock.
                unsafe { (at as *mut u16).write_unaligned(shown) };
            }
        });
        were.retain(|_, (id, _)| !of(*id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOSTER: u32 = 0xAAAA_0001;
    const FOOD: u32 = 0xAAAA_0002;
    const SIZE: usize = 0x150;

    /// Puts `v` at byte `at` of `to`.
    fn put(to: &mut [u64], at: usize, v: &[u8]) {
        // SAFETY: inside our own buffer, checked.
        assert!(at + v.len() <= to.len() * 8);
        unsafe { (to.as_mut_ptr().cast::<u8>()).add(at).copy_from(v.as_ptr(), v.len()) };
    }

    fn addr(of: &[u64]) -> usize {
        of.as_ptr() as usize
    }

    /// The title's pool and one list of records, built in our own memory.
    #[allow(clippy::vec_box)] // their addresses must not move
    struct Game {
        blips: Vec<u64>,
        sprites: Vec<Box<[u64; 2]>>,
        applied: Vec<Box<[u64; 1]>>,
        flags: Vec<u32>,
        pool: Vec<u64>,
        root: Box<[u64; 3]>,
        records: Vec<(Vec<u64>, Box<[u64; 1]>)>,
        slots: usize,
    }

    impl Game {
        /// `blips`: slot, id, sprite, modifier. `records`: their ids.
        fn new(slots: usize, blips: &[(usize, u32, u32, u32)], records: &[u32]) -> Self {
            let mut g = Self {
                blips: vec![0; slots * SIZE / 8],
                sprites: vec![],
                applied: vec![],
                flags: vec![0; slots],
                pool: vec![0; 8],
                root: Box::new([0; 3]),
                records: vec![],
                slots,
            };
            for &(i, id, sprite, modifier) in blips {
                g.flags[i] = 1;
                g.blip(i, id, sprite, modifier);
            }
            for &id in records.iter().rev() {
                let definition = Box::new([u64::from(id)]);
                let mut r = vec![0u64; 16];
                put(&mut r, 0, &(definition.as_ptr() as u64).to_le_bytes());
                put(&mut r, 0x10, &0x0101u16.to_le_bytes());
                put(&mut r, 0x58, &g.root[1].to_le_bytes());
                g.root[1] = addr(&r) as u64;
                g.records.insert(0, (r, definition));
            }
            let (items, flags) = (addr(&g.blips) as u64, g.flags.as_ptr() as u64);
            put(&mut g.pool, 0, &items.to_le_bytes());
            put(&mut g.pool, 8, &(SIZE as u32).to_le_bytes());
            put(&mut g.pool, 0xC, &(slots as u32).to_le_bytes());
            put(&mut g.pool, 0x28, &flags.to_le_bytes());
            put(&mut g.pool, 0x30, &1u32.to_le_bytes());
            g.root[0] = addr(&g.pool) as u64;
            g
        }

        fn blip(&mut self, i: usize, id: u32, sprite: u32, modifier: u32) {
            let at = i * SIZE;
            self.sprites.push(Box::new([0, u64::from(sprite)]));
            self.applied.push(Box::new([u64::from(modifier)]));
            let sprite_at = if sprite == 0 { 0 } else { self.sprites.last().unwrap().as_ptr() as u64 };
            let applied_at = self.applied.last().unwrap().as_ptr() as u64;
            put(&mut self.blips, at + 0xC8, &id.to_le_bytes());
            put(&mut self.blips, at + 0x128, &sprite_at.to_le_bytes());
            put(&mut self.blips, at + 0x44, &1u32.to_le_bytes());
            put(&mut self.blips, at + 0x48, &applied_at.to_le_bytes());
            put(&mut self.blips, at + 0x140, &handle(i).to_le_bytes());
            put(&mut self.blips, at + 0x144, &(i as u32).to_le_bytes());
        }

        fn places(&self) -> Places {
            let root = self.root.as_ptr() as usize;
            Places { pool: root, lists: [(root + 8, 0x58), (root + 16, 0x68)] }
        }

        fn removed(&self, i: usize) -> bool {
            read::<u8>(addr(&self.blips) + i * SIZE + 0x14A) != 0
        }

        fn shown(&self, record: usize) -> u16 {
            read(addr(&self.records[record].0) + 0x10)
        }

        /// One whole pass.
        fn pass(&self, icons: &mut MapIcons) {
            for _ in 0..self.slots.div_ceil(STEP) {
                icons.step(&self.places());
            }
            assert_eq!(icons.at, 0);
        }
    }

    fn handle(i: usize) -> i32 {
        ((i as i32) << 8) | 4
    }

    fn hiding(want: &[u32]) -> MapIcons {
        MapIcons { want: Want::sprites(want.to_vec()), ..MapIcons::default() }
    }

    #[test]
    fn a_kind_goes_wherever_it_is_and_comes_back() {
        let g = Game::new(8, &[(1, 10, ROOSTER, 0), (2, 11, ROOSTER, 0), (3, 12, FOOD, 0)], &[10, 11, 12]);
        let mut icons = hiding(&[ROOSTER]);
        g.pass(&mut icons);
        assert!(g.removed(1) && g.removed(2) && !g.removed(3));
        assert_eq!([0, 1, 2].map(|r| g.shown(r)), [0, 0, 0x0101]);
        // The title shows one again: off at the next pass.
        // SAFETY: our own record.
        unsafe { ((addr(&g.records[0].0) + 0x10) as *mut u16).write(0x0001) };
        g.pass(&mut icons);
        assert_eq!(g.shown(0), 0);
        icons.give_back(&g.places(), |_| true);
        assert_eq!([0, 1, 2].map(|r| g.shown(r)), [0x0001, 0x0101, 0x0101]);
        assert!(icons.were.is_empty());
    }

    #[test]
    fn an_id_with_another_picture_is_left_alone() {
        let mut g = Game::new(8, &[(1, 10, ROOSTER, 0), (2, 10, FOOD, 0), (3, 11, ROOSTER, 0)], &[10, 11]);
        let mut icons = hiding(&[ROOSTER]);
        g.pass(&mut icons);
        assert!(!g.removed(1) && !g.removed(2) && g.removed(3));
        assert_eq!([g.shown(0), g.shown(1)], [0x0101, 0]);
        // Another picture turns up with a hidden id: given back.
        g.blip(2, 11, FOOD, 0);
        g.pass(&mut icons);
        assert_eq!(g.shown(1), 0x0101);
        assert!(!icons.hidden.contains(&11));
    }

    #[test]
    fn scripts_the_players_and_a_waypoints_blips_stay() {
        let blips = [
            (1, PLAYER, 0, 0),
            (2, PLAYER, ROOSTER, 0),        // even with a listed picture
            (3, 0, ROOSTER, 0),             // no id
            (4, 10, ROOSTER, 0),            // no record: a script's
            (5, 11, ROOSTER, WAYPOINT_ON_IT),
            (7, 12, ROOSTER, 0),            // sixm's own
            (6, 0x03DA_4607, ROOSTER, 0),   // `roam` hides that one
        ];
        let g = Game::new(8, &blips, &[PLAYER, 11, 12, 0x03DA_4607]);
        // As `made`, without another test's pass taking it out between.
        let mut made = HashSet::from([handle(7)]);
        let pool = Pool::open(g.places().pool).unwrap();
        let looks = |i: usize, made: &HashSet<i32>| {
            let (at, h) = pool.blip(i).unwrap();
            look(at, h, &Want::sprites(vec![ROOSTER]), made)
        };
        assert_eq!(looks(2, &made), Some((PLAYER, Look::Kept)));
        assert_eq!(looks(3, &made), None);
        assert_eq!(looks(5, &made), Some((11, Look::Kept)));
        assert_eq!(looks(7, &made), Some((12, Look::Kept)));
        assert_eq!(pool.blip(0), None, "an empty slot");
        let mut icons = hiding(&[ROOSTER]);
        icons.listed.extend([10, 11, 12, 0x03DA_4607]);
        icons.kept.extend([PLAYER, 11, 12]);
        icons.found.extend([4, 5, 6, 7].map(|i| (i, handle(i))));
        icons.finish(&g.places(), pool, &made);
        assert!((1..8).all(|i| !g.removed(i)));
        assert!((0..4).all(|r| g.shown(r) == 0x0101));
        made.clear();
        assert_eq!(looks(7, &made), Some((12, Look::Listed)));
    }

    #[test]
    fn all_takes_every_records_icon_and_leaves_the_rest() {
        let blips = [
            (1, 10, ROOSTER, 0),
            (2, 11, FOOD, 0),
            (3, 11, ROOSTER, 0),            // one id, two pictures: both go
            (4, 12, 0, 0),                  // no picture read: still the game's
            (5, PLAYER, 0, 0),
            (6, 13, FOOD, 0),               // no record: a script's
            (7, 14, FOOD, WAYPOINT_ON_IT),
            (9, 0x03DA_4607, FOOD, 0),      // `roam` hides that one
        ];
        // 15: a record whose blip isn't in the pool: it goes too.
        let g = Game::new(16, &blips, &[10, 11, 12, PLAYER, 14, 15, 0x03DA_4607]);
        let pool = Pool::open(g.places().pool).unwrap();
        let (at, h) = pool.blip(2).unwrap();
        let ours = HashSet::from([h]);
        assert_eq!(look(at, h, &Want::all(), &ours), Some((11, Look::Kept)), "sixm's own");
        let mut icons = MapIcons { want: Want::all(), ..MapIcons::default() };
        g.pass(&mut icons);
        assert!([1, 2, 3, 4].iter().all(|&i| g.removed(i)));
        assert!([5, 6, 7, 9].iter().all(|&i| !g.removed(i)));
        assert_eq!((0..7).map(|r| g.shown(r)).collect::<Vec<_>>(), [0, 0, 0, 0x0101, 0x0101, 0, 0x0101]);
        assert!(icons.mixed.is_empty());
        icons.give_back(&g.places(), |_| true);
        assert!((0..7).all(|r| g.shown(r) == 0x0101));
    }

    #[test]
    fn the_survey_says_why_each_icon_is_there() {
        let blips = [(1, 10, ROOSTER, 0), (2, 13, FOOD, 0), (3, 0, FOOD, 0), (4, 11, FOOD, 0)];
        let g = Game::new(8, &blips, &[10, 11]);
        let mut icons = hiding(&[ROOSTER]);
        g.pass(&mut icons);
        let said = survey_in(&g.places(), 10).unwrap();
        assert!(said.contains("4 blips in 4 kinds, 2 records (1 shown), 2 ids"), "{said}");
        assert!(said.contains("1x going (taken off): sprite AAAA0001"), "{said}");
        assert!(said.contains("1x id with no record (not from a record: kept): sprite AAAA0002"), "{said}");
        assert!(said.contains("1x no id (not from a record: kept)"), "{said}");
        assert!(said.contains("1x record shown (not hidden yet): sprite AAAA0002"), "{said}");
    }

    #[test]
    fn wants_join_and_all_wins() {
        let a = Want::sprites(vec![3, 1, 3]);
        assert_eq!(a.sprites, [1, 3]);
        assert_eq!(a.clone().join(&Want::sprites(vec![2])).sprites, [1, 2, 3]);
        assert_eq!(a.join(&Want::all()), Want::all());
        assert!(Want::default().is_empty() && !Want::all().is_empty());
    }

    #[test]
    fn a_frame_reads_a_part_of_the_pool() {
        let g = Game::new(STEP * 2 + 1, &[(0, 10, ROOSTER, 0)], &[10]);
        let mut icons = hiding(&[ROOSTER]);
        icons.step(&g.places());
        assert_eq!(icons.at, STEP);
        icons.step(&g.places());
        assert!(!g.removed(0) && g.shown(0) != 0, "nothing until the whole pool was read");
        icons.step(&g.places());
        assert!(g.removed(0) && icons.at == 0);
    }

    #[test]
    fn a_blip_replaced_meanwhile_stays() {
        let mut g = Game::new(STEP + 1, &[(1, 10, ROOSTER, 0)], &[10, 11]);
        let mut icons = hiding(&[ROOSTER]);
        icons.step(&g.places());
        g.blip(1, 11, FOOD, 0);
        icons.step(&g.places());
        assert!(!g.removed(1));
    }

    #[test]
    fn a_pool_that_looks_wrong_is_left() {
        let mut g = Game::new(8, &[], &[]);
        put(&mut g.pool, 8, &8u32.to_le_bytes());
        assert!(Pool::open(g.places().pool).is_none());
        g.root[0] = 0;
        assert!(Pool::open(g.places().pool).is_none());
    }
}
