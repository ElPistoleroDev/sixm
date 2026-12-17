//! Static map blips for scripts (`map.blips`): many places that stay on the
//! map, such as every shop or house a server has, where `map.marks` is for a
//! few that come and go. Lua gets no handles: each resource gives its whole
//! list, at most [`MAX_BLIPS`] for all resources together, and the host makes
//! and removes the game's blips to match, a few each frame so a long list
//! doesn't stall one.
//!
//! A blip is made as a `map.marks` mark of kind `place` is: the game's store
//! style with the script's icon, or a plain point without one, and the label
//! shown when it is pointed at. GTA 6's blips take a style and a sprite; no
//! native for a colour or for keeping one to the nearby minimap is known, so
//! a list can't ask for either yet.
use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

use larp_mod_api::{Args, Mod, Vector3, natives as n};
use mlua::Table;

/// Blips for all resources together.
pub(crate) const MAX_BLIPS: usize = 1024;
/// Blips made a frame: a full list within about a second.
const ADD_PER_TICK: usize = 24;
/// How often some live blips are checked against the game.
const RECHECK: Duration = Duration::from_secs(1);
/// Blips checked each time.
const CHECK_PER_RECHECK: usize = 64;

type Pos = [f32; 3];

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Blip {
    pub(crate) pos: Pos,
    pub(crate) icon: Option<u32>,
    pub(crate) label: String,
}

/// What tells two blips apart: one with the same key needs no new game blip.
type Key = ([u32; 3], Option<u32>, String);

impl Blip {
    fn key(&self) -> Key {
        (self.pos.map(f32::to_bits), self.icon, self.label.clone())
    }
}

fn valid(pos: Pos) -> bool {
    pos.into_iter().all(|c| c.is_finite() && c.abs() < 100_000.0)
}

/// Checks one blip as a script gave it.
pub(crate) fn blip(x: f32, y: f32, z: f32, label: Option<&str>, icon: Option<&str>) -> Result<Blip, String> {
    let pos = [x, y, z];
    if !valid(pos) {
        return Err("a map blip needs finite x, y and z below 100000".to_owned());
    }
    let icon = icon.map(crate::race::icon).transpose()?;
    let label = crate::playerblips::label_text(label.unwrap_or("Place"));
    Ok(Blip { pos, icon, label })
}

/// `map.blips(list)`: a list of `{x, y, z, label?, icon?}` tables.
pub(crate) fn parse(list: &Table) -> mlua::Result<Vec<Blip>> {
    let mut out = Vec::new();
    for entry in list.sequence_values::<Table>() {
        let entry = entry?;
        if out.len() == MAX_BLIPS {
            return Err(mlua::Error::runtime(format!("at most {MAX_BLIPS} map blips")));
        }
        let label: Option<String> = entry.get("label")?;
        let icon: Option<String> = entry.get("icon")?;
        out.push(
            blip(entry.get("x")?, entry.get("y")?, entry.get("z")?, label.as_deref(), icon.as_deref())
                .map_err(mlua::Error::runtime)?,
        );
    }
    Ok(out)
}

/// Every resource's `map.blips` on one map, in resource-name order: past
/// [`MAX_BLIPS`] in all, a resource late in the order loses the rest.
pub(crate) fn merged(by_resource: &BTreeMap<String, Vec<Blip>>) -> Vec<Blip> {
    by_resource.values().flatten().take(MAX_BLIPS).cloned().collect()
}

pub(crate) fn supported(m: &Mod) -> bool {
    crate::race::supported(m)
}

/// The game's side, so the bookkeeping can be tested without it.
trait Backend {
    fn add(&mut self, blip: &Blip) -> Option<i32>;
    fn exists(&self, handle: i32) -> bool;
    fn remove(&mut self, handle: i32);
}

struct Native<'a>(&'a Mod);

impl Backend for Native<'_> {
    fn add(&mut self, blip: &Blip) -> Option<i32> {
        let style = if blip.icon.is_some() { crate::race::STYLE_STORE } else { crate::race::STYLE_RACE };
        let at = Vector3::new(blip.pos[0], blip.pos[1], blip.pos[2]);
        let h = self.0.call(n::BLIP_ADD_FOR_COORDS, &Args::new().int(style as i32).vector(at))?.int();
        if h == 0 || !self.exists(h) {
            return None;
        }
        crate::map_icons::made(h);
        if let Some(sprite) = blip.icon {
            let _ = self.0.call(n::SET_BLIP_SPRITE, &Args::new().int(h).int(sprite as i32).bool(true));
        }
        let _ = crate::playerblips::label(self.0, h, &blip.label);
        // An empty world takes the game's icons off; a script's stays.
        crate::markers::keep(h, true);
        Some(h)
    }
    fn exists(&self, handle: i32) -> bool {
        self.0.call(n::DOES_BLIP_EXIST, &Args::new().int(handle)).is_some_and(|r| r.bool())
    }
    fn remove(&mut self, mut handle: i32) {
        crate::markers::keep(handle, false);
        if self.exists(handle) {
            // The title dereferences and clears a writable 32-bit handle.
            let _ = self.0.call(n::REMOVE_BLIP, &Args::new().ptr(&mut handle));
        }
    }
}

#[derive(Default)]
pub(crate) struct MapBlips {
    live: Vec<(Blip, i32)>,
    /// The list last brought in line, while nothing was left to make.
    applied: Vec<Blip>,
    settled: bool,
    last_check: Option<Instant>,
    /// Where the next check of live blips starts.
    check_at: usize,
    add_failed: u32,
}

impl MapBlips {
    /// Removes the blips no longer asked for and makes up to `most` of the
    /// missing ones, in the order asked. True when nothing is left to make.
    fn reconcile(&mut self, want: &[Blip], most: usize, engine: &mut impl Backend) -> bool {
        let want = &want[..want.len().min(MAX_BLIPS)];
        let mut needed: HashMap<Key, usize> = HashMap::new();
        for w in want {
            *needed.entry(w.key()).or_default() += 1;
        }
        self.live.retain(|(blip, handle)| match needed.get_mut(&blip.key()) {
            Some(n) if *n > 0 => {
                *n -= 1;
                true
            }
            _ => {
                engine.remove(*handle);
                false
            }
        });
        let mut made = 0;
        let mut done = true;
        for w in want {
            let Some(n) = needed.get_mut(&w.key()) else { continue };
            if *n == 0 {
                continue;
            }
            if made == most {
                done = false;
                break;
            }
            *n -= 1;
            made += 1;
            match engine.add(w) {
                Some(handle) => self.live.push((w.clone(), handle)),
                None => self.add_failed = self.add_failed.saturating_add(1),
            }
        }
        done
    }

    /// Drops the live blips the game no longer has, a slice at a time; the
    /// next tick makes them again.
    fn check(&mut self, engine: &mut impl Backend) -> bool {
        if self.live.is_empty() {
            return false;
        }
        let start = self.check_at.min(self.live.len());
        let end = (start + CHECK_PER_RECHECK).min(self.live.len());
        let before = self.live.len();
        let mut i = start;
        let mut seen = 0;
        while i < self.live.len() && seen < end - start {
            if engine.exists(self.live[i].1) {
                i += 1;
            } else {
                self.live.remove(i);
            }
            seen += 1;
        }
        self.check_at = if i >= self.live.len() { 0 } else { i };
        self.live.len() != before
    }

    fn step(&mut self, want: &[Blip], now: Instant, engine: &mut impl Backend) {
        if self.last_check.is_none_or(|t| now.saturating_duration_since(t) >= RECHECK) {
            self.last_check = Some(now);
            if self.check(engine) {
                self.settled = false;
            }
        }
        if self.settled && want == self.applied {
            return;
        }
        self.settled = self.reconcile(want, ADD_PER_TICK, engine);
        self.applied = want.to_vec();
    }

    /// Each frame: brings the game's blips in line with the lists.
    pub(crate) fn tick(&mut self, m: &Mod, want: &[Blip]) {
        if want.is_empty() && self.live.is_empty() {
            self.applied.clear();
            self.settled = true;
            return;
        }
        self.step(want, Instant::now(), &mut Native(m));
    }

    fn drop_all(&mut self, engine: &mut impl Backend) {
        for (_, handle) in self.live.drain(..) {
            engine.remove(handle);
        }
        self.applied.clear();
        self.settled = false;
        self.check_at = 0;
    }

    /// Removes every script blip (leaving a server, or the host stopping).
    pub(crate) fn clear(&mut self, m: &Mod) {
        self.drop_all(&mut Native(m));
    }

    pub(crate) fn report(&self) -> String {
        format!("Map blips: live {} | create failed {}", self.live.len(), self.add_failed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Fake {
        next: i32,
        alive: std::collections::HashSet<i32>,
        added: usize,
        removed: usize,
    }
    impl Backend for Fake {
        fn add(&mut self, _: &Blip) -> Option<i32> {
            self.next += 1;
            self.alive.insert(self.next);
            self.added += 1;
            Some(self.next)
        }
        fn exists(&self, h: i32) -> bool {
            self.alive.contains(&h)
        }
        fn remove(&mut self, h: i32) {
            self.alive.remove(&h);
            self.removed += 1;
        }
    }

    fn at(i: usize) -> Blip {
        blip(i as f32, 0.0, 0.0, Some("Shop"), None).unwrap()
    }

    #[test]
    fn a_long_list_is_made_a_few_a_frame_and_kept() {
        let want: Vec<Blip> = (0..100).map(at).collect();
        let (mut b, mut g, now) = (MapBlips::default(), Fake::default(), Instant::now());
        for _ in 0..4 {
            b.step(&want, now, &mut g);
        }
        assert_eq!(g.added, 4 * ADD_PER_TICK);
        for _ in 0..4 {
            b.step(&want, now, &mut g);
        }
        assert_eq!((g.added, g.removed, b.live.len()), (100, 0, 100));
    }

    #[test]
    fn only_what_changed_is_remade() {
        let mut want: Vec<Blip> = (0..10).map(at).collect();
        let (mut b, mut g, now) = (MapBlips::default(), Fake::default(), Instant::now());
        b.step(&want, now, &mut g);
        want[3] = at(50);
        b.step(&want, now, &mut g);
        assert_eq!((g.added, g.removed, b.live.len()), (11, 1, 10));
        b.drop_all(&mut g);
        assert!(g.alive.is_empty());
    }

    #[test]
    fn a_blip_the_game_dropped_comes_back() {
        let want: Vec<Blip> = (0..3).map(at).collect();
        let (mut b, mut g, now) = (MapBlips::default(), Fake::default(), Instant::now());
        b.step(&want, now, &mut g);
        let gone = b.live[1].1;
        g.alive.remove(&gone);
        b.step(&want, now + RECHECK, &mut g);
        assert_eq!((g.added, b.live.len()), (4, 3));
    }

    #[test]
    fn all_resources_share_the_cap() {
        let mut by = BTreeMap::new();
        by.insert("a".to_owned(), (0..MAX_BLIPS).map(at).collect::<Vec<_>>());
        by.insert("b".to_owned(), vec![at(1)]);
        assert_eq!(merged(&by).len(), MAX_BLIPS);
        assert!(blip(f32::NAN, 0.0, 0.0, None, None).is_err());
        assert_eq!(blip(0.0, 0.0, 0.0, None, None).unwrap().label, "Place");
    }
}
