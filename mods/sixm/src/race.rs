//! Engine-owned markers for the race resource, at the checkpoints the race
//! script names (the next one, the one after, the finish, your grid spot).
//! Lua gets no handles and at most [`MAX_MARKS`] marks, each a position, a
//! kind and a short label; the host makes, moves and removes them and takes
//! them all away when the resource stops.
//!
//! Only the checkpoint to drive to is the game's own race checkpoint
//! ([`crate::script_markers`] kind [2]): one tall beam with its distance and
//! its map blip ("Checkpoint", or the flag of "Finish Line"). The ones after
//! it, the grid spot and each saved race's start ("Race: airport", shown
//! while no race is on) are plain map blips. A build without those natives
//! gets blips for all of them.
//!
//! While in a race the script can also lock this game's time, weather and
//! traffic to the race's own ([`set_lock`]), put the player in the race's car
//! and make the other racers' cars ghosts at the start ([`RaceCar`]);
//! nothing else sees it.
//!
//! The race itself (who is in it, the countdown, which checkpoints count,
//! the finish order) is the server's: see `docs/dev/races.md`.
use std::sync::Mutex;
use std::time::{Duration, Instant};

use larp_mod_api::{Args, Mod, Vector3, natives as n};
use mlua::Table;

pub(crate) const RESOURCE: &str = "race";
/// Shared by every resource: the race's own (four, and a start for each saved race) and
/// `map.marks` (banks, garages and the like on a roleplay server). The game's blip pool
/// holds hundreds (428 counted in free roam, 2026-12-16), so a server can mark its
/// places across the whole map; it was 20.
pub(crate) const MAX_MARKS: usize = 100;
/// How often live blips are checked against the game while nothing changes.
const RECHECK: Duration = Duration::from_millis(500);
/// `blip_style_objective`: the style the game's own missions give the place
/// to drive to next (read off mission blips; see the design note).
const STYLE_OBJECTIVE: u32 = 0x1857_A152;
/// The style and the sprite of the game's own race blips (the blue pin with
/// the chequered flag and the clock, as Gellhorn Raceway's), read off one
/// in the blip pool (`blipstyle list`). The style alone draws a plain dot;
/// the sprite gives the icon, and on the objective style it turns pink.
pub(crate) const STYLE_RACE: u32 = 0xC277_C3A0;
const SPRITE_RACE: u32 = 0x7FEC_961B;
/// `blip_style_store`: the style the game gives its own shops, and the one a
/// script's icon is put on. Seen in the game with five icons, 2026-12-16.
pub(crate) const STYLE_STORE: u32 = 0xFF09_764C;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// The checkpoint to drive through now.
    Next,
    /// The one after it, so a driver can take the line.
    After,
    /// The last checkpoint.
    Finish,
    /// Where this racer lines up before the start.
    Grid,
    /// Where a saved race can be started.
    Start,
    /// Where a race organizer stands: the race's blip, with no marker on
    /// the ground (the person there is the marker).
    Organizer,
    /// Any place a script wants on the map: a plain point, or the icon the
    /// mark names.
    Place,
}

impl Kind {
    pub(crate) fn parse(s: &str) -> Option<Kind> {
        Some(match s {
            "next" => Kind::Next,
            "after" => Kind::After,
            "finish" => Kind::Finish,
            "grid" => Kind::Grid,
            "start" => Kind::Start,
            "organizer" => Kind::Organizer,
            "place" => Kind::Place,
            _ => return None,
        })
    }
    /// The blip style for each kind. One style until the game's own race
    /// styles are found; the label tells them apart on the map.
    /// The one checkpoint to drive to: the only one that stands as a beam
    /// (the game draws every race checkpoint it makes as one).
    pub(crate) fn beam(self) -> bool {
        matches!(self, Kind::Next | Kind::Finish)
    }

    /// Stood on the ground found under it: the beams, and the starts'
    /// markers.
    pub(crate) fn grounded(self) -> bool {
        self.beam() || self == Kind::Start
    }

    fn style(self) -> u32 {
        match self {
            Kind::Next | Kind::After | Kind::Finish | Kind::Grid => STYLE_OBJECTIVE,
            Kind::Start | Kind::Organizer | Kind::Place => STYLE_RACE,
        }
    }

    /// The sprite put on the blip, where the style's own is not the look.
    fn sprite(self) -> Option<u32> {
        match self {
            Kind::Start | Kind::Organizer => Some(SPRITE_RACE),
            _ => None,
        }
    }
}

type Pos = [f32; 3];

/// `g_CBlipPool` (build 1.0.2.1, from the GotTwoApples mission-blip
/// research): a pool whose header holds the items (+0), the item size
/// (+8) and the slot count (+0xC). A blip keeps its style hash at +0x88,
/// the styles and modifiers applied to it at +0x44 (count) and +0x48
/// (list), a sprite override at +0x128 (its hash at +8) and its handle at
/// +0x140.
const BLIP_POOL: usize = 0x7BC_6828;

fn read<T: Copy + Default>(at: usize) -> T {
    let mut out = T::default();
    if crate::pool::readable(at, std::mem::size_of::<T>()) {
        // SAFETY: the bytes were just found readable; T is plain data.
        out = unsafe { (at as *const T).read_unaligned() };
    }
    out
}

/// `blipstyle list [n]`: the game's blips nearest the player, with the
/// style each was made with, what is applied to it and its sprite.
fn list_blips(m: &Mod, most: usize) -> Result<String, String> {
    let base = crate::pool::title().ok_or("no title")?;
    let pool: usize = read(base + BLIP_POOL);
    if pool == 0 {
        return Err("no blip pool".into());
    }
    let (items, size, count): (usize, u32, u32) = (read(pool), read(pool + 8), read(pool + 0xC));
    if items == 0 || !(0x14C..=0x1000).contains(&size) || count == 0 || count > 8192 {
        return Err(format!("blip pool header looks wrong: items {items:#x} size {size:#x} count {count}"));
    }
    let player = crate::game::player_ped(m).ok_or("no player")?;
    let me = crate::game::coords(m, player).ok_or("no player position")?;
    let mut found = Vec::new();
    for i in 0..count as usize {
        let b = items + i * size as usize;
        let handle: i32 = read(b + 0x140);
        let style: u32 = read(b + 0x88);
        // A live slot names itself: its index at +0x144 and in its handle.
        if handle == 0 || style == 0 || read::<u32>(b + 0x144) as usize != i || (handle as u32 >> 8) as usize != i {
            continue;
        }
        let applied: u32 = read(b + 0x44);
        let list: usize = read(b + 0x48);
        let applied: Vec<String> = (0..applied.min(8) as usize)
            .map(|k| format!("{:08X}", read::<u32>(list + k * 4)))
            .collect();
        let sprite_at: usize = read(b + 0x128);
        let sprite: u32 = if sprite_at == 0 { 0 } else { read(sprite_at + 8) };
        // Where it is, kept in the slot at +0xD0.
        let (x, y): (f32, f32) = (read(b + 0xD0), read(b + 0xD4));
        let far = ((x - me.x).powi(2) + (y - me.y).powi(2)).sqrt();
        let far = if far.is_finite() { far } else { f32::MAX };
        let (c8, e0): (u32, u32) = (read(b + 0xC8), read(b + 0xE0));
        found.push((far, format!("{handle:#x} style {style:08X} c8 {c8:08X} e0 {e0:08X} sprite {sprite:08X} applied [{}] at {x:.0},{y:.0} {far:.0} m", applied.join(" "))));
    }
    found.sort_by(|a, b| a.0.total_cmp(&b.0));
    let total = found.len();
    let lines: Vec<String> = found.into_iter().take(most).map(|(_, l)| l).collect();
    Ok(format!("{total} blips; nearest:\n{}", lines.join("\n")))
}

/// `blipstyle dump <handle>`: the pool's header and the slot a handle
/// names (index = handle >> 8), as words, for checking the layout.
fn dump_blip(handle: u32) -> Result<String, String> {
    let base = crate::pool::title().ok_or("no title")?;
    let pool: usize = read(base + BLIP_POOL);
    let head: Vec<String> = (0..0x40).step_by(8).map(|o| format!("+{o:X}={:X}", read::<u64>(pool + o))).collect();
    let (items, size): (usize, u32) = (read(pool), read(pool + 8));
    let slot = items + (handle as usize >> 8) * size as usize;
    let words: Vec<String> = (0..0x160).step_by(4).map(|o| format!("{o:X}:{:08X}", read::<u32>(slot + o))).collect();
    Ok(format!("pool {pool:#x} {}\nslot {slot:#x}\n{}", head.join(" "), words.chunks(8).map(|c| c.join(" ")).collect::<Vec<_>>().join("\n")))
}

/// Blips the `blipstyle` command made, for `blipstyle clear`.
static TRIED: Mutex<Vec<i32>> = Mutex::new(Vec::new());

/// The console's `blipstyle`, for finding the game's blip looks:
/// `blipstyle <style>[:<sprite>] ...` (a name or `0x` hash) makes a blip of
/// each in a row ahead of the player, labelled with its name (the game makes
/// one for any hash: look at the map); `clear` removes those, `remove
/// <handle> ...` any; `list [n]` gives the game's blips nearest the player
/// with their style, sprite and what is applied; `dump <handle>` the slot.
pub(crate) fn style_command<'a>(m: &Mod, w: impl Iterator<Item = &'a str>) -> Result<String, String> {
    let names: Vec<&str> = w.collect();
    if names.first() == Some(&"remove") {
        let mut gone = 0;
        for h in &names[1..] {
            let Ok(mut h) = i64::from_str_radix(h.trim_start_matches("0x"), 16).map(|h| h as i32) else { continue };
            let _ = m.call(n::REMOVE_BLIP, &Args::new().ptr(&mut h));
            gone += 1;
        }
        return Ok(format!("asked to remove {gone} blips"));
    }
    if names.first() == Some(&"dump") {
        let handle = names.get(1).and_then(|h| i64::from_str_radix(h.trim_start_matches("0x"), 16).ok()).ok_or("blipstyle dump <hex handle>")?;
        return dump_blip(handle as u32);
    }
    if names.first() == Some(&"list") {
        let most = names.get(1).and_then(|n| n.parse().ok()).unwrap_or(12);
        let list = list_blips(m, most)?;
        // The console keeps few lines, and a map has hundreds of blips.
        m.log(&list);
        return Ok(list);
    }
    if names.first() == Some(&"clear") || names.is_empty() {
        let all = std::mem::take(&mut *TRIED.lock().unwrap_or_else(|e| e.into_inner()));
        for mut h in all.iter().copied() {
            let _ = m.call(n::REMOVE_BLIP, &Args::new().ptr(&mut h));
        }
        return if names.is_empty() {
            Err("blipstyle <style>[:<sprite>] ... | clear | remove <handle> ... | list [n] | dump <handle>".into())
        } else {
            Ok(format!("removed {} blips", all.len()))
        };
    }
    let player = crate::game::player_ped(m).ok_or("no player")?;
    let (mut made, mut refused) = (Vec::new(), Vec::new());
    let hash = |s: &str| match s.strip_prefix("0x") {
        Some(hex) => u32::from_str_radix(hex, 16).map_err(|_| format!("{s}: not a hash")),
        None => Ok(crate::script_markers::joaat(s)),
    };
    for (i, full) in names.iter().enumerate() {
        // `style:sprite` also gives it a sprite (SET_BLIP_SPRITE).
        let (name, sprite) = match full.split_once(':') {
            Some((a, b)) => (a, Some(hash(b)?)),
            None => (*full, None),
        };
        let style = hash(name)?;
        let (at, _) = crate::world::ahead_of(m, player, 15.0 + 15.0 * i as f32).ok_or("no player position")?;
        let h = m
            .call(n::BLIP_ADD_FOR_COORDS, &Args::new().int(style as i32).vector(at))
            .map_or(0, |r| r.int());
        let exists = h != 0 && m.call(n::DOES_BLIP_EXIST, &Args::new().int(h)).is_some_and(|r| r.bool());
        if exists {
            if let Some(sprite) = sprite {
                let _ = m.call(n::SET_BLIP_SPRITE, &Args::new().int(h).int(sprite as i32).bool(true));
            }
            crate::playerblips::label(m, h, name);
            crate::map_icons::made(h);
            TRIED.lock().unwrap_or_else(|e| e.into_inner()).push(h);
            made.push(format!("{name}={style:08X}@{h:#x}"));
        } else {
            refused.push(format!("{name}={style:08X}"));
        }
    }
    Ok(format!("made: {} | refused: {}", made.join(" "), refused.join(" ")))
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Mark {
    pub(crate) pos: Pos,
    pub(crate) kind: Kind,
    pub(crate) label: String,
    /// The sprite the script asked for, in place of the kind's own.
    pub(crate) icon: Option<u32>,
}

impl Mark {
    fn sprite(&self) -> Option<u32> {
        self.icon.or(self.kind.sprite())
    }
    fn style(&self) -> u32 {
        if self.icon.is_some() { STYLE_STORE } else { self.kind.style() }
    }
}

/// A map icon as a script names it: the sprite's own name, or its hash as
/// `0x` and 1 to 8 hex digits (a script has no other way to say one whose
/// name isn't known). The game makes a blip for any hash, without a picture
/// when it has none: not an error here.
pub(crate) fn icon(s: &str) -> Result<u32, String> {
    let hash = match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(hex) if (1..=8).contains(&hex.len()) => u32::from_str_radix(hex, 16).ok(),
        Some(_) => None,
        None if (1..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') => {
            Some(crate::script_markers::joaat(&s.to_ascii_lowercase()))
        }
        None => None,
    };
    hash.filter(|h| *h != 0).ok_or_else(|| format!("unknown map icon {s:?}: use a sprite's name or its 0x hash"))
}

fn valid(pos: Pos) -> bool {
    pos.into_iter()
        .all(|c| c.is_finite() && c.abs() < 100_000.0)
}

/// Checks one mark as a script gave it.
pub(crate) fn mark(
    x: f32,
    y: f32,
    z: f32,
    kind: &str,
    label: Option<&str>,
    icon_name: Option<&str>,
) -> Result<Mark, String> {
    let pos = [x, y, z];
    if !valid(pos) {
        return Err("a race mark needs finite x, y and z below 100000".to_owned());
    }
    let kind = Kind::parse(kind).ok_or_else(|| {
        format!("unknown race mark kind {kind:?}: use next, after, finish, grid, start, organizer or place")
    })?;
    let icon = icon_name.map(icon).transpose()?;
    if icon.is_some() && kind.beam() {
        return Err("a next or finish mark is the game's own checkpoint: it takes no icon".to_owned());
    }
    let label = crate::playerblips::label_text(label.unwrap_or(match kind {
        Kind::Next | Kind::After => "Checkpoint",
        Kind::Finish => "Finish",
        Kind::Grid => "Grid",
        Kind::Start => "Race",
        Kind::Organizer => "Race organizer",
        Kind::Place => "Place",
    }));
    Ok(Mark { pos, kind, label, icon })
}

/// `race.marks(list)`: a list of `{x, y, z, kind, label?, icon?}` tables.
pub(crate) fn parse(list: &Table) -> mlua::Result<Vec<Mark>> {
    let mut out = Vec::new();
    for entry in list.sequence_values::<Table>() {
        let entry = entry?;
        if out.len() == MAX_MARKS {
            return Err(mlua::Error::runtime(format!(
                "at most {MAX_MARKS} race marks"
            )));
        }
        let label: Option<String> = entry.get("label")?;
        let kind: String = entry.get("kind")?;
        let icon: Option<String> = entry.get("icon")?;
        out.push(
            mark(
                entry.get("x")?,
                entry.get("y")?,
                entry.get("z")?,
                &kind,
                label.as_deref(),
                icon.as_deref(),
            )
            .map_err(mlua::Error::runtime)?,
        );
    }
    Ok(out)
}

/// Every resource's `map.marks` on one map, in resource-name order: the
/// game is given at most [`MAX_MARKS`], so a resource late in the order
/// loses the ones past that.
pub(crate) fn merged(by_resource: &std::collections::BTreeMap<String, Vec<Mark>>) -> Vec<Mark> {
    by_resource.values().flatten().take(MAX_MARKS).cloned().collect()
}

pub(crate) fn supported(m: &Mod) -> bool {
    crate::playerblips::supported(m)
}

/// The weathers a race can lock: the names the server's `weather` takes.
const WEATHERS: [&str; 9] = ["sunny", "clear", "clouds", "overcast", "fog", "drizzle", "rain", "thunder", "hurricane"];

/// A racer's own time, weather and traffic, held while in the race.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Lock {
    pub(crate) hour: u8,
    pub(crate) minute: u8,
    /// The weather's hash; 0 keeps the server's.
    pub(crate) weather: u32,
    pub(crate) traffic: bool,
}

static LOCK: Mutex<Option<Lock>> = Mutex::new(None);

/// Checks `race.world{hour, minute, weather, traffic}` as a script gave it.
pub(crate) fn lock(hour: u8, minute: u8, weather: Option<&str>, traffic: bool) -> Result<Lock, String> {
    if hour > 23 || minute > 59 {
        return Err("a race's time is hour 0-23 and minute 0-59".to_owned());
    }
    let weather = match weather {
        None => 0,
        Some(w) => {
            let w = w.to_ascii_lowercase();
            if !WEATHERS.contains(&w.as_str()) {
                return Err(format!("unknown weather {w:?}: use {}", WEATHERS.join(", ")));
            }
            crate::script_markers::joaat(&w)
        }
    };
    Ok(Lock { hour, minute, weather, traffic })
}

pub(crate) fn set_lock(lock: Option<Lock>) {
    *LOCK.lock().unwrap_or_else(|e| e.into_inner()) = lock;
}

pub(crate) fn current_lock() -> Option<Lock> {
    *LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether this game shares none of its own people, traffic and parked
/// cars: wherever its own vehicles are cleared ([`sweeps`]), in a race
/// without traffic and in free roam on a server with `ambient = false`
/// (`ambient`: the server's, `free_roam`: not in the story). What the game
/// still has standing about there is being cleared, not shown to the
/// others. Each racer's game shared its street life into the race
/// otherwise: one game put 131 cars and 32 people there in four minutes of
/// one race (2026-12-14), each made and taken away again in the others'
/// games, and so many things near each racer that the server sent the race
/// cars themselves half as often. Without ambient life, one game near one
/// other player shared 616 such things in 20 minutes (2026-12-15).
pub(crate) fn no_street_life(ambient: Option<bool>, free_roam: bool) -> bool {
    shares_nothing(current_lock().map(|l| l.traffic), ambient, free_roam)
}

/// What is cleared is not shared: the same rule as [`sweeps`].
fn shares_nothing(race_traffic: Option<bool>, ambient: Option<bool>, free_roam: bool) -> bool {
    sweeps(race_traffic, ambient, free_roam)
}

/// The server's world as this game should show it: the race's own while
/// one is locked. The clock stands still at the race's time.
pub(crate) fn locked(mut w: larp_net::World) -> larp_net::World {
    let Some(l) = current_lock() else { return w };
    (w.hour, w.minute, w.second) = (l.hour, l.minute, 0);
    if l.weather != 0 {
        w.weather = l.weather;
        w.weather_segment = None;
    }
    if !l.traffic {
        w.ambient = false;
    }
    w
}

/// The game's handles for marks: `kind` says which family a handle is in
/// (a race checkpoint's or a blip's).
trait Backend {
    fn add(&mut self, mark: &Mark) -> Option<i32>;
    fn exists(&self, handle: i32, kind: Kind) -> bool;
    fn label(&mut self, handle: i32, kind: Kind, text: &str) -> bool;
    /// False when it could not be moved in place (it is then remade).
    fn move_to(&mut self, handle: i32, kind: Kind, pos: Pos) -> bool;
    fn remove(&mut self, handle: i32, kind: Kind);
}

struct Native<'a> {
    m: &'a Mod,
    checkpoints: bool,
}
impl<'a> Native<'a> {
    fn new(m: &'a Mod) -> Self {
        Self { m, checkpoints: crate::script_markers::supported(m) }
    }
    /// Whether this kind is one of the game's race checkpoints here.
    fn checkpoint(&self, kind: Kind) -> bool {
        self.checkpoints && kind.beam()
    }
}
fn vec(pos: Pos) -> Vector3 {
    Vector3::new(pos[0], pos[1], pos[2])
}
impl Backend for Native<'_> {
    fn add(&mut self, mark: &Mark) -> Option<i32> {
        let (pos, kind) = (mark.pos, mark.kind);
        if self.checkpoint(kind) {
            return crate::script_markers::checkpoint(self.m, vec(pos), true, kind == Kind::Finish);
        }
        let h = self
            .m
            .call(
                n::BLIP_ADD_FOR_COORDS,
                &Args::new().int(mark.style() as i32).vector(vec(pos)),
            )?
            .int();
        if h == 0 || !self.exists(h, kind) {
            return None;
        }
        crate::map_icons::made(h);
        if let Some(sprite) = mark.sprite() {
            let _ = self.m.call(n::SET_BLIP_SPRITE, &Args::new().int(h).int(sprite as i32).bool(true));
        }
        // An empty world takes the game's icons off; a script's stays.
        crate::markers::keep(h, true);
        Some(h)
    }
    fn exists(&self, handle: i32, kind: Kind) -> bool {
        // A checkpoint made without its trigger stays until removed.
        self.checkpoint(kind)
            || self
                .m
                .call(n::DOES_BLIP_EXIST, &Args::new().int(handle))
                .is_some_and(|r| r.bool())
    }
    fn label(&mut self, handle: i32, kind: Kind, text: &str) -> bool {
        // A checkpoint's blip carries the game's own name.
        self.checkpoint(kind) || crate::playerblips::label(self.m, handle, text)
    }
    fn move_to(&mut self, handle: i32, kind: Kind, pos: Pos) -> bool {
        !self.checkpoint(kind)
            && self
                .m
                .call(
                    n::SET_BLIP_COORDS,
                    &Args::new().int(handle).vector(vec(pos)),
                )
                .is_some_and(|r| r.bool())
    }
    fn remove(&mut self, mut handle: i32, kind: Kind) {
        crate::markers::keep(handle, false);
        if self.checkpoint(kind) {
            crate::script_markers::remove(self.m, handle);
        } else if self.exists(handle, kind) {
            // The title dereferences and clears a writable 32-bit handle.
            let _ = self.m.call(n::REMOVE_BLIP, &Args::new().ptr(&mut handle));
        }
    }
}

struct Live {
    handle: i32,
    mark: Mark,
}

#[derive(Default)]
pub(crate) struct RaceMarks {
    /// One slot per mark, in the order the script listed them.
    live: Vec<Option<Live>>,
    /// The list last reconciled, to skip the work while it stays the same.
    applied: Vec<Mark>,
    last: Option<Instant>,
    add_failed: u32,
    /// The ground found under beam marks, by the place the script gave.
    grounds: Vec<(Pos, f32)>,
    starts: Vec<StartMarker>,
}

/// How far below a mark the ground is looked for, and from how far above it.
const GROUND_BELOW: f32 = 5.0;
const GROUND_ABOVE: f32 = 1.0;

/// Whether `ground` is the ground under a mark at height `z`: only what the
/// game found between a little above it and a few metres below. With nothing
/// loaded there the game reads 0 or nothing.
pub(crate) fn ground_fits(z: f32, ground: f32) -> bool {
    ground.is_finite() && ground <= z + GROUND_ABOVE && ground >= z - GROUND_BELOW
}

/// The ground under `pos` (`GET_GROUND_Z_AND_NORMAL_FOR_3D_COORD`: the place,
/// then where it writes the height and the slope).
fn ground_under(m: &Mod, pos: Pos) -> Option<f32> {
    let mut z = [f32::NAN; 8];
    let mut normal = [0.0f32; 8];
    let from = Vector3::new(pos[0], pos[1], pos[2] + GROUND_ABOVE);
    let found = m
        .call(
            n::GET_GROUND_Z_AND_NORMAL_FOR_3D_COORD,
            &Args::new().vector(from).ptr(z.as_mut_ptr()).ptr(normal.as_mut_ptr()),
        )?
        .bool();
    (found && ground_fits(pos[2], z[0])).then_some(z[0])
}

/// How far above a race's car the ground is looked for, and how far below
/// it may be: a grid spot has the start line's height, and on a bumpy track a
/// row behind it can be well above the ground or inside a bump.
const CAR_GROUND_UP: f32 = 4.0;
const CAR_GROUND_DOWN: f32 = 12.0;
/// How long a car to be held waits for its ground to load before it is held
/// where it is.
const CAR_GROUND_WAIT: Duration = Duration::from_secs(3);

/// Whether `ground` can be the ground under a car made at height `z`.
pub(crate) fn car_ground_fits(z: f32, ground: f32) -> bool {
    ground.is_finite() && ground <= z + CAR_GROUND_UP && ground >= z - CAR_GROUND_DOWN
}

/// The ground under a car made at `at`, looked for from above it.
fn car_ground(m: &Mod, at: Vector3) -> Option<f32> {
    let mut z = [f32::NAN; 8];
    let mut normal = [0.0f32; 8];
    let from = Vector3::new(at.x, at.y, at.z + CAR_GROUND_UP);
    let found = m
        .call(
            n::GET_GROUND_Z_AND_NORMAL_FOR_3D_COORD,
            &Args::new().vector(from).ptr(z.as_mut_ptr()).ptr(normal.as_mut_ptr()),
        )?
        .bool();
    (found && car_ground_fits(at.z, z[0])).then_some(z[0])
}

#[test]
fn a_cars_ground_is_looked_for_above_and_below_it() {
    assert!(car_ground_fits(10.0, 10.0));
    assert!(car_ground_fits(10.0, 14.0), "inside a bump");
    assert!(car_ground_fits(10.0, 0.5), "a row down a slope");
    assert!(!car_ground_fits(10.0, 15.0), "a bridge overhead");
    assert!(!car_ground_fits(10.0, -5.0), "nothing loaded: far below");
    assert!(!car_ground_fits(10.0, f32::NAN));
}

fn d2(a: Pos, b: Pos) -> f32 {
    a.into_iter().zip(b).map(|(x, y)| (x - y) * (x - y)).sum()
}

/// The game's marker standing at each saved race's start, as each mark
/// asked for it, and its handle.
/// How far above the ground found the start's cylinder stands: on it
/// exactly, its foot sinks into the road a little.
const START_UP: f32 = 0.12;

struct StartMarker {
    at: Pos,
    handle: Option<i32>,
}

impl RaceMarks {
    fn reconcile(&mut self, want: &[Mark], engine: &mut impl Backend) {
        let want = &want[..want.len().min(MAX_MARKS)];
        self.live.resize_with(MAX_MARKS, || None);
        for (i, slot) in self.live.iter_mut().enumerate() {
            let target = want.get(i);
            // The same look still in the game: move and relabel in place.
            if let (Some(live), Some(w)) = (slot.as_mut(), target) {
                let kind = w.kind;
                if live.mark.kind == kind && live.mark.icon == w.icon && engine.exists(live.handle, kind) {
                    let stays = d2(live.mark.pos, w.pos) < 0.1225;
                    if stays || engine.move_to(live.handle, kind, w.pos) {
                        live.mark.pos = w.pos;
                        if live.mark.label != w.label && engine.label(live.handle, kind, &w.label) {
                            live.mark.label.clone_from(&w.label);
                        }
                        continue;
                    }
                }
            }
            if let Some(old) = slot.take() {
                engine.remove(old.handle, old.mark.kind);
            }
            if let Some(w) = target {
                match engine.add(w) {
                    Some(handle) => {
                        let mut mark = w.clone();
                        if !engine.label(handle, w.kind, &w.label) {
                            mark.label.clear();
                        }
                        *slot = Some(Live { handle, mark });
                    }
                    None => self.add_failed = self.add_failed.saturating_add(1),
                }
            }
        }
        self.applied = want.to_vec();
    }

    fn drop_all(&mut self, engine: &mut impl Backend) {
        for live in self.live.drain(..).flatten() {
            engine.remove(live.handle, live.mark.kind);
        }
        self.applied.clear();
        self.last = None;
    }

    /// Removes every race blip (the resource stopped, leaving a server).
    pub(crate) fn clear(&mut self, m: &Mod) {
        self.drop_all(&mut Native::new(m));
        self.drop_starts(m);
    }

    fn drop_starts(&mut self, m: &Mod) {
        for h in self.starts.drain(..).filter_map(|s| s.handle) {
            crate::script_markers::remove(m, h);
        }
    }

    /// The game's pink cylinder on the ground at each saved race's start
    /// (where a race is opened or joined), as well as its blip.
    fn place_starts(&mut self, m: &Mod, want: &[Mark]) {
        let wanted: Vec<Pos> = want.iter().filter(|w| w.kind == Kind::Start).map(|w| w.pos).collect();
        if self.starts.iter().map(|s| s.at).eq(wanted.iter().copied()) {
            return;
        }
        self.drop_starts(m);
        for at in wanted {
            let handle = crate::script_markers::model_marker(m, crate::script_markers::MODEL_CYLINDER_PINK, vec([at[0], at[1], at[2] + START_UP]), [0.0; 3]);
            self.starts.push(StartMarker { at, handle });
        }
    }

    pub(crate) fn report(&self, m: &Mod) -> String {
        format!(
            "Race marks: natives {} | live {} | create failed {} | beams on the ground {}{}",
            if supported(m) { "ready" } else { "missing" },
            self.live.iter().flatten().count(),
            self.add_failed,
            self.grounds.len(),
            self.grounds.first().map_or(String::new(), |(p, g)| format!(" ({:.1} m down)", p[2] - g))
        )
    }

    /// Looks for the ground under the beams not yet stood on it. A track's
    /// points are where a player was, about a metre up; the ground under one
    /// far off is not loaded yet, so it is looked for again.
    fn probe_grounds(&mut self, m: &Mod, want: &[Mark]) {
        self.grounds.retain(|(p, _)| want.iter().any(|w| w.kind.grounded() && w.pos == *p));
        for w in want.iter().filter(|w| w.kind.grounded()) {
            if !self.grounds.iter().any(|(p, _)| *p == w.pos)
                && let Some(g) = ground_under(m, w.pos)
            {
                self.grounds.push((w.pos, g));
            }
        }
    }

    /// The marks with each beam on the ground found under it.
    fn on_ground(&self, want: &[Mark]) -> Vec<Mark> {
        want.iter()
            .map(|w| {
                let mut w = w.clone();
                if w.kind.grounded()
                    && let Some((_, g)) = self.grounds.iter().find(|(p, _)| *p == w.pos)
                {
                    w.pos[2] = *g;
                }
                w
            })
            .collect()
    }

    /// Each frame: brings the game's blips in line with what the script
    /// asked for when it changed, and re-checks them twice a second.
    pub(crate) fn tick(&mut self, m: &Mod, enabled: bool, want: &[Mark]) {
        if !enabled {
            if !self.live.is_empty() {
                self.clear(m);
            }
            return;
        }
        let now = Instant::now();
        let due = self
            .last
            .is_none_or(|t| now.saturating_duration_since(t) >= RECHECK);
        if due {
            self.probe_grounds(m, want);
        }
        let want = self.on_ground(want);
        if crate::script_markers::supported(m) {
            self.place_starts(m, &want);
        }
        if want == self.applied && !due {
            return;
        }
        self.last = Some(now);
        self.reconcile(&want, &mut Native::new(m));
    }
}

/// How far apart two cars' middles are once they are no longer inside each
/// other (a car is about five metres long).
pub(crate) const APART: f32 = 6.0;
/// How long the player is tried in the race's car before giving up.
const SEAT_FOR: Duration = Duration::from_secs(20);
/// The least time between two resets: the one before must have landed.
const RESET_GAP: Duration = Duration::from_millis(1500);
/// How far above a reset point the car is put, before it is set on its wheels.
const RESET_UP: f32 = 0.5;

/// Whether to put the racer back at their reset point now: asked to (the
/// server sent them back), or out of the car they had been seated in. Only
/// once the race has given a point (after GO), and not again before the last
/// reset has landed.
pub(crate) fn resets(point: bool, asked: bool, seated_and_out: bool, too_soon: bool) -> bool {
    point && !too_soon && (asked || seated_and_out)
}

/// The see-through of a ghost car (255 is solid).
const GHOST_ALPHA: i32 = 140;

/// A ghost made solid and seen again. The pair's no-collision is asked
/// again with the flag the game drops once the two no longer touch: the
/// ghost's own flag (false) lasts until changed.
fn solid(m: &Mod, ours: larp_mod_api::Guid, other: larp_mod_api::Guid) {
    use crate::world::existence;
    if existence(m, ours) == Some(true) && existence(m, other) == Some(true) {
        let _ = m.call(n::SET_ENTITY_NO_COLLISION_ENTITY, &Args::new().guid(ours).guid(other).bool(true));
        let _ = m.call(n::SET_ENTITY_NO_COLLISION_ENTITY, &Args::new().guid(other).guid(ours).bool(true));
    }
    if existence(m, other) == Some(true) {
        let _ = m.call(n::RESET_ENTITY_ALPHA, &Args::new().guid(other));
    }
}

/// How often, how far around the player and how many at a time the game's
/// own vehicles are cleared from a race with no traffic.
const SWEEP_EVERY: Duration = Duration::from_secs(1);
const SWEEP_REACH: f32 = 300.0;
const SWEEP_MOST: usize = 4;
/// The farthest the game's own vehicles (and people) are deleted from the
/// player, when deleting is on at all (`clearing on`). Most of what the
/// sweep took (2026-12-16, before each crash) was far off: the game's report
/// counted 111 of its 154 vehicles in its cheapest far-off form
/// ("superdummy") and none in full ("real"). Such a vehicle is a lighter
/// record the game's traffic and parking keep moving and swap in and out by
/// themselves, and deleting one under them is the prime suspect for the
/// crash a second later. Whether a vehicle is in that form cannot be read
/// here (no checked native, and `IS_ENTITY_ON_SCREEN` is not checked
/// either), so near is the stand-in: close to the player is where the game
/// keeps vehicles in full. It is not a proof: the same report had no full
/// vehicle at all with the player on foot.
pub(crate) const CLEAR_NEAR: f32 = 50.0;
// Only the near part of what the sweep counts is ever deleted.
const _: () = assert!(CLEAR_NEAR < SWEEP_REACH);
/// The game made a model the sweep had just taken away again and again
/// (2026-12-16: the same models 3 to 8 a second for 16 minutes, then the game
/// crashed). Cleared this often within [`CHURN_WINDOW`], a model is left alone
/// for [`MODEL_REST`]; that many of all kinds, the sweep rests for [`PAUSE`].
const CHURN_WINDOW: Duration = Duration::from_secs(60);
const MODEL_AGAIN: usize = 6;
const MODEL_REST: Duration = Duration::from_secs(300);
const RATE_MOST: usize = 120;
const PAUSE: Duration = Duration::from_secs(120);

/// Whether a vehicle of this population type is the game's own: a script's
/// (a mod's, sixm's) or a player's reads 7 or more, and 0 is unknown.
pub(crate) fn games_own(population: Option<i32>) -> bool {
    population.is_some_and(|t| (1..7).contains(&t))
}

/// How far `g` is from `at` and its population type, when it is one of the
/// game's own vehicles within `reach`: not a shared car, not a copy of one,
/// not one sixm or a script made, and not already going.
fn street_car(m: &Mod, g: larp_mod_api::Guid, at: larp_mod_api::Vector3, reach: f32) -> Option<(f32, i32)> {
    if crate::objects::is_object(g) || crate::puppets::is_puppet(g) || crate::is_ours(g) {
        return None;
    }
    let far = larp_mod_api::game::coords(m, g)?.distance(at);
    if far >= reach {
        return None;
    }
    let population = m.call(n::GET_ENTITY_POPULATION_TYPE, &Args::new().guid(g)).map(|r| r.int());
    population.filter(|_| games_own(population)).map(|p| (far, p))
}

/// The most `car.clear_street` takes away in one call.
pub(crate) const CLEAR_MOST: usize = 32;

/// `car.clear_street(radius, at?)`: takes away the game's own vehicles within
/// `radius` of `at` (none: the player), the nearest first, as
/// [`RaceCar::sweep_traffic`] does. Never the one the player is in. How many,
/// or why not.
pub(crate) fn clear_street(m: &Mod, at: Option<larp_mod_api::Vector3>, radius: f32) -> Result<usize, &'static str> {
    if !crate::story::free(m) {
        return Err("not in free roam");
    }
    let me = larp_mod_api::game::player_ped(m).ok_or("no player")?;
    let at = at.or_else(|| larp_mod_api::game::coords(m, me)).ok_or("no player")?;
    let mine = crate::world::vehicle_of(m, me);
    let mut found: Vec<_> = crate::pool::vehicles()
        .ok_or("no native")?
        .into_iter()
        .filter(|g| Some(*g) != mine)
        .filter_map(|g| street_car(m, g, at, radius).map(|(far, _)| (far, g)))
        .collect();
    found.sort_by(|a, b| a.0.total_cmp(&b.0));
    found.truncate(CLEAR_MOST);
    for (_, g) in &found {
        crate::puppets::retire_car(m, *g);
    }
    if !found.is_empty() {
        m.log(&format!("car.clear_street: cleared {} of the game's vehicles", found.len()));
    }
    Ok(found.len())
}

/// Whether the game's own vehicles around the player are cleared: in a race
/// as it says, elsewhere in free roam on a server with `ambient = false`.
fn sweeps(race_traffic: Option<bool>, ambient: Option<bool>, free_roam: bool) -> bool {
    race_traffic.map_or(free_roam && ambient == Some(false), |on| !on)
}

/// Why [`sweeps`] says no, for the `sweep` report.
fn sweep_off(race_traffic: Option<bool>, ambient: Option<bool>, free_roam: bool) -> Option<&'static str> {
    if sweeps(race_traffic, ambient, free_roam) {
        return None;
    }
    Some(match (race_traffic, ambient) {
        (Some(_), _) => "a race with traffic",
        (None, None) => "no world from a server yet",
        (None, Some(true)) => "the server's ambient is on",
        (None, Some(false)) => "story mode, or the screen is faded",
    })
}

/// Why a vehicle near the player is not cleared.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Stay {
    /// The player is in it, or it is the last car they sat in.
    Players,
    /// One the player has sat in before.
    Used,
    /// A shared car: a player's, the server's or a script's.
    Shared,
    /// Another player's car here, or one being made or checked for them.
    Copy,
    /// Being taken away already.
    Retired,
    /// One sixm made (`car`, `spawn`).
    Ours,
    /// A mission's or a script's.
    Mission,
    /// Its population type is not one of the game's own (read with it).
    Type,
    /// A player, a copy or a script's person sits in it.
    Rider,
    /// Something could not be read.
    Unread,
    /// Its model keeps coming back: left alone for a while.
    Back,
    /// Farther than [`CLEAR_NEAR`]: likely the game's far-off form.
    Far,
}

impl Stay {
    fn name(self) -> &'static str {
        match self {
            Self::Players => "player's",
            Self::Used => "used",
            Self::Shared => "shared",
            Self::Copy => "copy",
            Self::Retired => "going",
            Self::Ours => "sixm's",
            Self::Mission => "mission",
            Self::Type => "type",
            Self::Rider => "rider",
            Self::Unread => "unread",
            Self::Back => "comes back",
            Self::Far => "far",
        }
    }
}

/// What the game says of a vehicle sixm has no claim on: whether it is a
/// mission's, its population type, and whether everyone in it is the game's
/// own (`None`: could not be read). Only all three agreeing clears it.
fn stays_by_reads(mission: Option<bool>, population: Option<i32>, riders: Option<bool>) -> Option<Stay> {
    match (mission, riders) {
        (Some(true), _) => Some(Stay::Mission),
        (None, _) => Some(Stay::Unread),
        _ if population.is_none() => Some(Stay::Unread),
        _ if !games_own(population) => Some(Stay::Type),
        (_, Some(false)) => Some(Stay::Rider),
        (_, None) => Some(Stay::Unread),
        (Some(false), Some(true)) => None,
    }
}

/// How fast the game makes vehicles near the player and the sweep takes
/// them, so that it backs off instead of deleting what the game keeps making.
#[derive(Default)]
pub(crate) struct Churn {
    /// Each clear within the window, and its model.
    clears: std::collections::VecDeque<(Instant, u64)>,
    /// Vehicles within reach not there at the look before, by look.
    news: std::collections::VecDeque<(Instant, u32)>,
    seen: std::collections::HashSet<larp_mod_api::Guid>,
    looked: bool,
    /// Models left alone, until when.
    resting: std::collections::BTreeMap<u64, Instant>,
    paused_until: Option<Instant>,
}

impl Churn {
    fn forget_old(&mut self, now: Instant) {
        let old = |at: &Instant| now.saturating_duration_since(*at) >= CHURN_WINDOW;
        while self.clears.front().is_some_and(|(at, _)| old(at)) {
            self.clears.pop_front();
        }
        while self.news.front().is_some_and(|(at, _)| old(at)) {
            self.news.pop_front();
        }
        self.resting.retain(|_, until| now < *until);
        if self.paused_until.is_some_and(|until| now >= until) {
            self.paused_until = None;
        }
    }

    /// The vehicles within reach at a look: the new ones are counted from
    /// the second look on.
    fn look(&mut self, now: Instant, near: std::collections::HashSet<larp_mod_api::Guid>) {
        let new = near.iter().filter(|g| !self.seen.contains(*g)).count() as u32;
        if self.looked && new > 0 {
            self.news.push_back((now, new));
        }
        self.looked = true;
        self.seen = near;
    }

    fn paused(&self, now: Instant) -> Option<Duration> {
        self.paused_until.map(|until| until.saturating_duration_since(now))
    }

    fn rests(&self, model: u64, now: Instant) -> bool {
        self.resting.get(&model).is_some_and(|until| now < *until)
    }

    /// A clear of `model`; what to log once if the sweep backs off.
    fn cleared(&mut self, now: Instant, model: u64) -> Vec<String> {
        self.clears.push_back((now, model));
        let mut said = Vec::new();
        let again = self.clears.iter().filter(|(_, md)| *md == model).count();
        if again >= MODEL_AGAIN && !self.rests(model, now) {
            self.resting.insert(model, now + MODEL_REST);
            said.push(format!(
                "traffic: model {model:x} cleared {again} times in {} s, the game keeps making it: left alone for {} s",
                CHURN_WINDOW.as_secs(), MODEL_REST.as_secs()
            ));
        }
        if self.clears.len() >= RATE_MOST && self.paused_until.is_none() {
            self.paused_until = Some(now + PAUSE);
            said.push(format!(
                "traffic: {} vehicles cleared in {} s, the game keeps making them: no clearing for {} s",
                self.clears.len(), CHURN_WINDOW.as_secs(), PAUSE.as_secs()
            ));
        }
        said
    }

    fn line(&self, now: Instant) -> String {
        let made: u32 = self.news.iter().map(|(_, n)| n).sum();
        let mut line = format!("last {} s: {made} new vehicles within {SWEEP_REACH:.0} m, {} cleared", CHURN_WINDOW.as_secs(), self.clears.len());
        if let Some(left) = self.paused(now) {
            line += &format!("; paused {} s more (too many came back)", left.as_secs());
        }
        if !self.resting.is_empty() {
            let models: Vec<String> = self.resting.keys().map(|md| format!("{md:x}")).collect();
            line += &format!("; left alone: {}", models.join(" "));
        }
        line
    }
}

/// One look of the sweep, for the `sweep` report.
#[derive(Default)]
pub(crate) struct SweepNote {
    at: Option<Instant>,
    /// The game's list of vehicles could not be read: nothing was looked at.
    unknown: bool,
    /// Deleting is off (`clearing on` turns it on): only counted.
    counting: bool,
    near: usize,
    cleared: usize,
    /// Not looked at: the look's most were cleared first.
    later: usize,
    stayed: std::collections::BTreeMap<Stay, u32>,
    /// Population types of those left for theirs.
    types: std::collections::BTreeMap<i32, u32>,
}

impl SweepNote {
    fn stay(&mut self, why: Stay, population: Option<i32>) {
        *self.stayed.entry(why).or_default() += 1;
        if why == Stay::Type
            && let Some(t) = population
        {
            *self.types.entry(t).or_default() += 1;
        }
    }

    fn line(&self, now: Instant) -> String {
        let Some(at) = self.at else { return "no look yet".into() };
        if self.unknown {
            return "the game's vehicle list could not be read: nothing cleared".into();
        }
        if self.counting {
            return format!(
                "last look {:.1} s ago: {} within {SWEEP_REACH:.0} m, none cleared (deleting the game's own is off; `clearing on` to test it)",
                now.saturating_duration_since(at).as_secs_f32(),
                self.near
            );
        }
        let stayed: Vec<String> = self.stayed.iter().map(|(why, n)| format!("{} {n}", why.name())).collect();
        let types: Vec<String> = self.types.iter().map(|(t, n)| format!("{t}x{n}")).collect();
        format!(
            "last look {:.1} s ago: {} within {SWEEP_REACH:.0} m, {} cleared, {} for the next look; stayed: {}{}",
            now.saturating_duration_since(at).as_secs_f32(),
            self.near,
            self.cleared,
            self.later,
            if stayed.is_empty() { "none".into() } else { stayed.join(", ") },
            if types.is_empty() { String::new() } else { format!(" (types {})", types.join(" ")) }
        )
    }
}

/// Whether a shared car may be made a ghost: one of the race's, or any
/// where the script has not said which are.
pub(crate) fn may_ghost(only: Option<&std::collections::HashSet<u32>>, id: u32) -> bool {
    only.is_none_or(|cars| cars.contains(&id))
}

/// Whether another racer's car stays a ghost: while the start's ghosting is
/// on, and after it while it was one (`was`) and is still inside (or unknown
/// against) ours. Once let go, a pair never turns ghost again by driving close.
pub(crate) fn stays_ghost(on: bool, was: bool, gap: Option<f32>) -> bool {
    on || was && gap.is_none_or(|d| d < APART)
}

/// The race's car on this game: the player put in it when it comes, and the
/// other racers' cars made ghosts of it while the script says so.
#[derive(Default)]
pub(crate) struct RaceCar {
    /// The shared object that is the race's car, from `race.seat`.
    car: Option<u32>,
    /// Until when (and when last) to try the player in it.
    seat_until: Option<Instant>,
    seat_tried: Option<Instant>,
    /// Whether the player has been in it: from then on they are put back
    /// whenever they are out of it.
    seated: bool,
    /// The car whose engine was started for the player.
    engine: Option<larp_mod_api::Guid>,
    /// Held still (before GO), and the car held.
    hold: bool,
    held: Option<larp_mod_api::Guid>,
    /// A held car whose thaw failed (logged once).
    unthawed: Option<larp_mod_api::Guid>,
    /// The car set down on the ground before it was held, or since when
    /// its ground is waited for.
    grounded: Option<larp_mod_api::Guid>,
    ground_since: Option<(larp_mod_api::Guid, Instant)>,
    ghost: bool,
    /// `race.ghost_only`: the race's cars (shared object ids), the only ones
    /// made ghosts. None (a script from before it): every shared car here.
    only: Option<std::collections::HashSet<u32>>,
    /// Pairs (ours, theirs) made ghosts, to make solid again.
    ghosted: Vec<(larp_mod_api::Guid, larp_mod_api::Guid)>,
    /// Since the ghosts were let go: the closest another shared car's middle
    /// came to ours. Cars that hit each other stay about two metres apart
    /// or more; one that passes through comes to nothing.
    closest: Option<f32>,
    /// The game's own vehicles cleared, and when last looked for.
    swept: u32,
    /// The last car the player sat in that is not a shared one (their own,
    /// say, left at the start): never cleared with the traffic.
    kept: Option<larp_mod_api::Guid>,
    swept_at: Option<Instant>,
    /// Why the sweep is off, and its last look.
    sweep_off: Option<&'static str>,
    sweep_note: SweepNote,
    churn: Churn,
    /// Ghost calls the game would not take, and the alpha last read back from
    /// a ghost (for the `blips` report).
    refused: u32,
    alpha: Option<i32>,
    /// `race.respawn`: where the racer goes back to (the last checkpoint
    /// passed, facing the next; degrees), whether to go now, and when last.
    respawn: Option<(Pos, f32)>,
    reset_asked: bool,
    reset_at: Option<Instant>,
    /// Resets done, and those that found the car wrecked (the player was
    /// put there on foot; the server makes a new car).
    resets: u32,
    wrecks: u32,
}

impl RaceCar {
    /// `race.seat(id)`: seat the player in that object once it is here; nil
    /// forgets the car (and lets the ghosts go as they part).
    pub(crate) fn seat(&mut self, car: Option<u32>) {
        self.car = car;
        self.seat_until = car.map(|_| Instant::now() + SEAT_FOR);
        self.seat_tried = None;
        self.seated = false;
        self.engine = None;
    }

    /// Whether the race has the player's seat (`race.seat` is set): then no
    /// script's `seat.put` moves them.
    pub(crate) fn has_car(&self) -> bool {
        self.car.is_some()
    }

    /// `race.respawn(point, now)`: where a racer who gets out is put back,
    /// in their car, repaired; `now` puts them there at once. None: out of
    /// the car they are put back in it where it is.
    pub(crate) fn respawn(&mut self, at: Option<(Pos, f32)>, now: bool) {
        self.reset_asked = now && at.is_some();
        self.respawn = at;
    }

    /// Resets done, and the wrecked ones among them.
    pub(crate) fn resets(&self) -> (u32, u32) {
        (self.resets, self.wrecks)
    }

    pub(crate) fn grid_held(&self) -> bool { self.hold || self.held.is_some() }

    /// `race.hold(on)`: the race's car held still (before GO).
    pub(crate) fn hold(&mut self, on: bool) {
        self.hold = on;
    }

    pub(crate) fn ghost(&mut self, on: bool) {
        if self.ghost && !on {
            self.closest = None;
        }
        self.ghost = on;
    }

    /// `race.ghost_only(ids)`: only these cars are ghosts to ours; nil, any
    /// shared car here.
    pub(crate) fn ghost_only(&mut self, cars: Option<Vec<u32>>) {
        self.only = cars.map(|c| c.into_iter().collect());
    }

    /// The resource stopped: everything solid again, nothing to seat.
    pub(crate) fn clear(&mut self, m: &Mod) {
        for (ours, other) in self.ghosted.drain(..) {
            solid(m, ours, other);
        }
        self.unhold(m);
        // A car still held (its thaw failed) is kept, to be let go later.
        let (swept, resets, wrecks, kept, held) = (self.swept, self.resets, self.wrecks, self.kept, self.held);
        *self = Self::default();
        (self.swept, self.resets, self.wrecks, self.kept, self.held) = (swept, resets, wrecks, kept, held);
    }

    /// Lets the held car go. Its handle is kept until the game says it is
    /// no longer frozen, or it is gone: tried again each tick, as a car
    /// forgotten frozen stays still for good.
    fn unhold(&mut self, m: &Mod) {
        let Some(car) = self.held else { return };
        let exists = crate::world::existence(m, car);
        let thawed = exists == Some(true)
            && m.call(n::FREEZE_ENTITY_POSITION, &Args::new().guid(car).bool(false)).is_some()
            && larp_mod_api::script::entity::is_entity_frozen(m, car) == Some(false);
        if let_go(exists, thawed) {
            self.held = None;
            self.unthawed = None;
        } else if self.unthawed != Some(car) {
            self.unthawed = Some(car);
            m.log("race: the race's car did not thaw; tried again each tick");
        }
    }

    pub(crate) fn report(&self) -> String {
        format!(
            "Race car: {} | seating {} | seated {} | held {} | ghost {} | ghosts {} | closest since let go {} | traffic cleared {} | refused {} | alpha {} | reset point {} | resets {} ({} wrecked)",
            self.car.map_or("none".into(), |c| format!("object {c}")),
            self.seat_until.is_some(),
            self.seated,
            self.held.is_some(),
            self.ghost,
            self.ghosted.len(),
            self.closest.map_or("-".into(), |d| format!("{d:.1} m")),
            self.swept,
            self.refused,
            self.alpha.map_or("-".into(), |a| a.to_string()),
            self.respawn.map_or("-".into(), |(p, h)| format!("{:.0},{:.0},{:.0} facing {h:.0}", p[0], p[1], p[2])),
            self.resets,
            self.wrecks
        )
    }

    pub(crate) fn tick(&mut self, m: &Mod, view: Option<&larp_net::View>) {
        let lock = current_lock();
        if lock.is_none() || self.kept.is_none() {
            // Outside a race (and up to the frame it begins): the player's own car.
            if let Some(v) = larp_mod_api::game::player_ped(m).and_then(|p| crate::world::vehicle_of(m, p))
                && !crate::objects::is_object(v)
            {
                self.kept = Some(v);
            }
        }
        // Cars parked before the server's `ambient = false` came through stay:
        // turning the game's amounts down only stops new ones.
        let ambient = view.and_then(|v| v.world_now()).map(|w| w.ambient);
        let free_roam = !crate::story::active(m) && crate::world::screen_faded_in(m);
        self.sweep_off = sweep_off(lock.map(|l| l.traffic), ambient, free_roam);
        if sweeps(lock.map(|l| l.traffic), ambient, free_roam) {
            self.sweep_traffic(m, ambient == Some(false), crate::npcs::deletes_games_own());
        }
        if self.car.is_none() && self.ghosted.is_empty() && !self.ghost && self.held.is_none() {
            return;
        }
        let Some(view) = view else {
            // A thaw that failed is tried again while not connected too.
            if !self.hold {
                self.unhold(m);
            }
            return;
        };
        let mine = self.car.and_then(|id| crate::objects::paint_vehicle(view, id)).map(|(g, _)| g);
        let me = larp_mod_api::game::player_ped(m);
        self.seat_player(m, me, mine);
        self.hold_car(m, mine);
        // My car (or the one I am in) against every other shared car here:
        // in the race's own part of the world those are the racers'.
        let ours = mine.or_else(|| me.and_then(|p| crate::world::vehicle_of(m, p)));
        let at = ours.and_then(|g| larp_mod_api::game::coords(m, g));
        let mut now_ghosted = Vec::new();
        if let Some(ours) = ours {
            for (id, other) in crate::objects::vehicle_ids(view) {
                if other == ours || !may_ghost(self.only.as_ref(), id) {
                    continue;
                }
                let gap = at.zip(larp_mod_api::game::coords(m, other)).map(|(a, b)| {
                    ((a.x - b.x).powi(2) + (a.y - b.y).powi(2) + (a.z - b.z).powi(2)).sqrt()
                });
                if !self.ghost
                    && let Some(d) = gap
                    && self.closest.is_none_or(|c| d < c)
                {
                    if d < 1.5 && self.closest.is_none_or(|c| c >= 1.5) {
                        m.log(&format!("race: a car let go of came {d:.1} m from ours (passed through)"));
                    }
                    self.closest = Some(d);
                }
                if !stays_ghost(self.ghost, self.ghosted.contains(&(ours, other)), gap) {
                    continue;
                }
                // Asked again every frame. The last argument must be false:
                // with true the cars still hit each other (seen in the game).
                let calls = [
                    m.call(n::SET_ENTITY_NO_COLLISION_ENTITY, &Args::new().guid(ours).guid(other).bool(false)),
                    m.call(n::SET_ENTITY_NO_COLLISION_ENTITY, &Args::new().guid(other).guid(ours).bool(false)),
                    m.call(n::SET_ENTITY_ALPHA, &Args::new().guid(other).int(GHOST_ALPHA).bool(false)),
                ];
                self.refused = self.refused.saturating_add(calls.iter().filter(|c| c.is_none()).count() as u32);
                self.alpha = m.call(n::GET_ENTITY_ALPHA, &Args::new().guid(other)).map(|r| r.int());
                now_ghosted.push((ours, other));
            }
        }
        for (a, b) in std::mem::take(&mut self.ghosted) {
            if !now_ghosted.contains(&(a, b)) {
                solid(m, a, b);
            }
        }
        self.ghosted = now_ghosted;
    }

    /// Before GO the race's car is held still: no jumping the start.
    fn hold_car(&mut self, m: &Mod, car: Option<larp_mod_api::Guid>) {
        let want = if self.hold { car } else { None };
        if self.held != want {
            self.unhold(m);
        }
        if let Some(car) = want
            && self.held.is_none()
            && self.set_down(m, car)
            && m.call(n::FREEZE_ENTITY_POSITION, &Args::new().guid(car).bool(true)).is_some()
        {
            self.held = Some(car);
        }
    }

    /// Puts a car on the ground under it, once, before it is held still:
    /// made at its grid spot's height, it could hang in the air until GO
    /// (or sit in a bump). True once done, or once its ground has not loaded
    /// in [`CAR_GROUND_WAIT`] (then it is held where it is).
    fn set_down(&mut self, m: &Mod, car: larp_mod_api::Guid) -> bool {
        use crate::world;
        if self.grounded == Some(car) {
            return true;
        }
        let since = match self.ground_since {
            Some((c, t)) if c == car => t,
            _ => {
                let t = Instant::now();
                self.ground_since = Some((car, t));
                t
            }
        };
        let Some(at) = larp_mod_api::game::coords(m, car) else { return false };
        match car_ground(m, at) {
            Some(ground) => {
                let heading = world::heading(m, car).unwrap_or(0.0);
                let _ = world::set_coords_heading_no_offset(m, car, Vector3::new(at.x, at.y, ground + RESET_UP), heading);
                world::on_ground(m, car);
                if (ground - at.z).abs() > 0.5 {
                    m.log(&format!("race: the car set down on the ground, {:+.1} m", ground - at.z));
                }
            }
            None if since.elapsed() < CAR_GROUND_WAIT => return false,
            None => m.log("race: no ground found under the car; held where it is"),
        }
        self.grounded = Some(car);
        self.ground_since = None;
        true
    }

    /// Clears the game's own vehicles (traffic, planes, parked cars) around
    /// the player: a race's world has none, nor has a server's with
    /// `ambient = false`. The last car the player drove stays. Taken away the way sixm retires
    /// its copies (hidden and frozen now, deleted a few at a time). With
    /// `riders` (the server's ambient is off) the game's own people in them go too.
    /// Without `delete` ([`crate::npcs::deletes_games_own`], off unless asked)
    /// it only counts what the game makes, for `sweep`.
    fn sweep_traffic(&mut self, m: &Mod, riders: bool, delete: bool) {
        let now = Instant::now();
        if self.swept_at.is_some_and(|t| now.saturating_duration_since(t) < SWEEP_EVERY) {
            return;
        }
        self.swept_at = Some(now);
        let Some(me) = larp_mod_api::game::player_ped(m) else { return };
        let Some(here) = larp_mod_api::game::coords(m, me) else { return };
        let Some(all) = crate::pool::vehicles() else {
            self.sweep_note = SweepNote { at: Some(now), unknown: true, ..SweepNote::default() };
            return;
        };
        let mine = crate::world::vehicle_of(m, me);
        // Nearest first: what the look's most leaves is the farthest.
        let mut near: Vec<(f32, larp_mod_api::Guid, Vector3)> = all.into_iter()
            .filter_map(|g| larp_mod_api::game::coords(m, g).map(|c| (c.distance(here), g, c)))
            .filter(|(far, _, _)| *far < SWEEP_REACH)
            .collect();
        near.sort_by(|a, b| a.0.total_cmp(&b.0));
        self.churn.forget_old(now);
        self.churn.look(now, near.iter().map(|(_, g, _)| *g).collect());
        let mut note = SweepNote { at: Some(now), near: near.len(), ..SweepNote::default() };
        if !delete {
            note.counting = true;
            self.sweep_note = note;
            return;
        }
        if self.churn.paused(now).is_some() {
            note.later = near.len();
            self.sweep_note = note;
            return;
        }
        let mut cleared = Vec::new();
        let mut said = Vec::new();
        for (far, g, at) in near {
            if far > CLEAR_NEAR {
                note.stay(Stay::Far, None);
                continue;
            }
            if cleared.len() >= SWEEP_MOST || self.churn.paused(now).is_some() {
                note.later += 1;
                continue;
            }
            let (stay, population) = self.stays(m, g, at, me, mine);
            if let Some(why) = stay {
                note.stay(why, population);
                continue;
            }
            let model = crate::world::model_of(m, g).unwrap_or(0);
            if self.churn.rests(model, now) {
                note.stay(Stay::Back, population);
                continue;
            }
            if riders {
                crate::ambient_off::clear_riders(m, g, me);
            }
            crate::puppets::retire_car(m, g);
            said.extend(self.churn.cleared(now, model));
            cleared.push(format!("{model:x}/{}", population.unwrap_or(-1)));
        }
        note.cleared = cleared.len();
        self.sweep_note = note;
        for line in said {
            m.log(&line);
        }
        if !cleared.is_empty() {
            self.swept = self.swept.saturating_add(cleared.len() as u32);
            m.log(&format!("traffic: cleared {} of the game's vehicles (model/population: {})", cleared.len(), cleared.join(" ")));
        }
    }

    /// Why the sweep leaves `g` (at `at`; `me` the player, `mine` what they
    /// sit in), with its population type when read. `None`: it is cleared.
    fn stays(&self, m: &Mod, g: larp_mod_api::Guid, at: Vector3, me: larp_mod_api::Guid, mine: Option<larp_mod_api::Guid>) -> (Option<Stay>, Option<i32>) {
        let claim = if Some(g) == mine || Some(g) == self.kept {
            Some(Stay::Players)
        } else if crate::puppets::retired(g) || crate::world::delete_asked(g) {
            Some(Stay::Retired)
        } else if crate::objects::is_object(g) {
            Some(Stay::Shared)
        } else if crate::puppets::is_puppet(g) {
            Some(Stay::Copy)
        } else if crate::is_ours(g) {
            Some(Stay::Ours)
        } else if crate::parked::protected_car(g) {
            Some(Stay::Used)
        } else {
            None
        };
        if claim.is_some() {
            return (claim, None);
        }
        let Some(model) = crate::world::model_of(m, g).filter(|model| *model != 0) else { return (Some(Stay::Unread), None) };
        if crate::puppets::possible_copy(g, model, at) {
            return (Some(Stay::Copy), None);
        }
        let population = m.call(n::GET_ENTITY_POPULATION_TYPE, &Args::new().guid(g)).map(|r| r.int());
        let mission = m.call(n::IS_ENTITY_A_MISSION_ENTITY, &Args::new().guid(g)).map(|r| r.bool());
        // Seats are read only for one that would otherwise go.
        let riders = if mission == Some(false) && games_own(population) {
            crate::ambient_off::riders_unclaimed(m, g, me)
        } else {
            Some(true)
        };
        (stays_by_reads(mission, population, riders), population)
    }

    /// `mod sixm sweep [radius]`: whether the game's own vehicles are being
    /// cleared and what the last look did; with a radius, each vehicle in it
    /// (nearest first) and what the sweep makes of it.
    pub(crate) fn sweep_report(&self, m: &Mod, radius: Option<f32>) -> String {
        let now = Instant::now();
        let mut out = format!(
            "Ambient sweep: {} | {} | {} | {} cleared since joining",
            match self.sweep_off {
                Some(why) => format!("off ({why})"),
                None if !crate::npcs::deletes_games_own() => "counting only".to_owned(),
                None => format!("on, deleting within {CLEAR_NEAR:.0} m"),
            },
            self.sweep_note.line(now),
            self.churn.line(now),
            self.swept
        );
        let Some(radius) = radius else { return out };
        let Some(me) = larp_mod_api::game::player_ped(m) else { return out + "\nno player" };
        let Some(here) = larp_mod_api::game::coords(m, me) else { return out + "\nno player position" };
        let mine = crate::world::vehicle_of(m, me);
        let mut near: Vec<(f32, larp_mod_api::Guid, Vector3)> = crate::pool::vehicles().unwrap_or_default().into_iter()
            .filter_map(|g| larp_mod_api::game::coords(m, g).map(|c| (c.distance(here), g, c)))
            .filter(|(far, _, _)| *far < radius)
            .collect();
        near.sort_by(|a, b| a.0.total_cmp(&b.0));
        let total = near.len();
        for (far, g, at) in near.into_iter().take(20) {
            let (stay, population) = self.stays(m, g, at, me, mine);
            let stay = if far > CLEAR_NEAR { Some(Stay::Far) } else { stay };
            out += &format!(
                "\n{:x} {far:.0} m {:.1} m/s type {}: {}",
                crate::world::model_of(m, g).unwrap_or(0),
                crate::world::speed(m, g),
                population.map_or("-".to_owned(), |t| t.to_string()),
                stay.map_or("would be cleared", |why| why.name())
            );
        }
        if total > 20 {
            out += &format!("\n(and {} more)", total - 20);
        }
        out
    }

    /// Puts the player in the race's car when it comes (tried for
    /// [`SEAT_FOR`]), starts its engine, and once they have been in it puts
    /// them back whenever they get out: a racer stays in their car.
    fn seat_player(&mut self, m: &Mod, me: Option<larp_mod_api::Guid>, car: Option<larp_mod_api::Guid>) {
        if self.car.is_none() {
            return;
        }
        let now = Instant::now();
        if !self.seated
            && let Some(until) = self.seat_until
            && now >= until
        {
            self.seat_until = None;
            m.log("race: could not seat the player in the race's car");
        }
        if !self.seated && self.seat_until.is_none() {
            return;
        }
        let Some(me) = me else { return };
        // At its wheel: a passenger in it is not seated (and is moved over).
        let driving = car.is_some_and(|c| drives(me, crate::world::seat_occupant(m, c, -1)));
        let out = !driving;
        let too_soon = self.reset_at.is_some_and(|t| now.saturating_duration_since(t) < RESET_GAP);
        if let Some(at) = self.respawn
            && resets(true, self.reset_asked, self.seated && out && !crate::world::is_dead(m, me), too_soon)
        {
            self.reset(m, me, car, at);
            return;
        }
        let Some(car) = car else { return };
        if driving {
            if !self.seated {
                self.seated = true;
                self.seat_until = None;
                m.log(&format!("race: seated in the race's car (object {:?})", self.car));
            }
            if self.engine != Some(car) {
                self.engine = Some(car);
                crate::world::set_engine(m, car, true);
            }
            return;
        }
        self.engine = None;
        // Not while a move is under way: once it has landed (its car comes
        // as it settles).
        let waits = crate::tp::seat_waits();
        if crate::world::is_dead(m, me) || !crate::seat::may_try(now, self.seat_tried, waits) {
            return;
        }
        self.seat_tried = Some(now);
        if crate::world::put_in(m, me, car, -1) && self.seated {
            m.log("race: put the player back in the race's car");
        }
    }

    /// Puts the racer back at `at`: the car repaired, still, on its wheels
    /// and facing the next checkpoint, with them in it. A car past repair
    /// (or gone) leaves them there on foot, counted as a wreck: the script
    /// asks the server for a new car.
    fn reset(&mut self, m: &Mod, me: larp_mod_api::Guid, car: Option<larp_mod_api::Guid>, (at, heading): (Pos, f32)) {
        self.reset_asked = false;
        self.reset_at = Some(Instant::now());
        self.resets = self.resets.saturating_add(1);
        // On the ground there, where it is loaded: the grid's height is the
        // start line's, and a bumpy track's rows are above or below it.
        let here = Vector3::new(at[0], at[1], at[2]);
        let to = Vector3::new(at[0], at[1], car_ground(m, here).unwrap_or(at[2]) + RESET_UP);
        let car = car.filter(|&c| {
            crate::damage::fixed(m, c);
            crate::damage::alive(m, c)
        });
        let Some(car) = car else {
            self.wrecks = self.wrecks.saturating_add(1);
            let _ = crate::world::set_coords(m, me, to);
            m.log("race: the race's car is wrecked; the player is put back on foot");
            return;
        };
        crate::world::set_velocity(m, car, Vector3::new(0.0, 0.0, 0.0));
        let _ = crate::world::set_coords_heading_no_offset(m, car, to, heading);
        crate::world::on_ground(m, car);
        if crate::world::ped_in_seat(m, car, -1) != Some(me) {
            crate::world::put_in(m, me, car, -1);
        }
        crate::world::set_engine(m, car, true);
        self.engine = Some(car);
        m.log(&format!("race: put back at {:.0},{:.0},{:.0}, repaired", at[0], at[1], at[2]));
    }
}

/// Whether `me` drives the race's car, from who its driver's seat holds
/// (None: unreadable).
fn drives(me: larp_mod_api::Guid, driver: Option<Option<larp_mod_api::Guid>>) -> bool {
    driver == Some(Some(me))
}

/// Whether a held car's handle may go: it thawed, or it is gone. Unknown
/// (the game's answer refused) keeps it.
fn let_go(exists: Option<bool>, thawed: bool) -> bool {
    thawed || exists == Some(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[derive(Default)]
    struct Mock {
        next: i32,
        handles: BTreeMap<i32, (Pos, Kind)>,
        labels: BTreeMap<i32, String>,
        moved: usize,
        removed: usize,
        /// Like the game's race checkpoints: they can't be moved.
        fixed: bool,
    }
    impl Backend for Mock {
        fn add(&mut self, mark: &Mark) -> Option<i32> {
            let (pos, kind) = (mark.pos, mark.kind);
            self.next += 1;
            self.handles.insert(self.next, (pos, kind));
            Some(self.next)
        }
        fn exists(&self, h: i32, _: Kind) -> bool {
            self.handles.contains_key(&h)
        }
        fn label(&mut self, h: i32, _: Kind, text: &str) -> bool {
            self.labels.insert(h, text.to_owned());
            true
        }
        fn move_to(&mut self, h: i32, _: Kind, pos: Pos) -> bool {
            let Some(e) = self.handles.get_mut(&h).filter(|_| !self.fixed) else {
                return false;
            };
            e.0 = pos;
            self.moved += 1;
            true
        }
        fn remove(&mut self, h: i32, _: Kind) {
            if self.handles.remove(&h).is_some() {
                self.removed += 1;
            }
        }
    }

    fn m(x: f32, kind: &str, label: &str) -> Mark {
        mark(x, 0.0, 0.0, kind, Some(label), None).unwrap()
    }

    #[test]
    fn map_marks_of_all_resources_share_one_map() {
        let mut by = std::collections::BTreeMap::new();
        assert!(merged(&by).is_empty());
        by.insert("taxi".to_owned(), vec![m(1.0, "next", "Pickup")]);
        by.insert("bus".to_owned(), vec![m(2.0, "after", "Stop")]);
        // In resource-name order, each resource's own order kept.
        let all = merged(&by);
        assert_eq!(
            all.iter().map(|w| w.label.as_str()).collect::<Vec<_>>(),
            ["Stop", "Pickup"]
        );
        // Never more than the game is given.
        by.insert(
            "a-lot".to_owned(),
            (0..MAX_MARKS + 10)
                .map(|i| m(i as f32, "after", "Many"))
                .collect(),
        );
        let all = merged(&by);
        assert_eq!(all.len(), MAX_MARKS);
        assert!(all.iter().all(|w| w.label == "Many"));
        // A stopped resource's marks go.
        by.remove("a-lot");
        assert_eq!(merged(&by).len(), 2);
    }

    #[test]
    fn marks_are_checked() {
        assert!(mark(f32::NAN, 0.0, 0.0, "next", None, None).is_err());
        assert!(mark(0.0, 200_000.0, 0.0, "next", None, None).is_err());
        assert!(mark(0.0, 0.0, 0.0, "boost", None, None).is_err());
        assert_eq!(mark(1.0, 2.0, 3.0, "finish", None, None).unwrap().label, "Finish");
        // An organizer is a race's blip (its look) with nothing on the ground.
        let o = mark(1.0, 2.0, 3.0, "organizer", None, None).unwrap();
        assert_eq!((o.kind, o.label.as_str()), (Kind::Organizer, "Race organizer"));
        assert_eq!((o.kind.style(), o.kind.sprite()), (Kind::Start.style(), Kind::Start.sprite()));
        assert!(!o.kind.grounded());
        assert_eq!(

            mark(1.0, 2.0, 3.0, "next", Some("~Check<point> 2~"), None)
                .unwrap()
                .label,
            "Checkpoint 2"
        );
    }

    #[test]
    fn a_place_is_a_plain_point_or_the_icon_it_names() {
        let place = |icon| mark(1.0, 2.0, 3.0, "place", None, icon);
        // No icon: the race's style alone, which the game draws as a point.
        let p = place(None).unwrap();
        assert_eq!((p.label.as_str(), p.sprite(), p.kind.grounded(), p.kind.beam()), ("Place", None, false, false));
        // By name, whatever its case, or by hash.
        let named = place(Some("Blip_Garage")).unwrap().icon;
        assert_eq!(named, Some(crate::script_markers::joaat("blip_garage")));
        assert_eq!(place(Some("0x7FEC961B")).unwrap().sprite(), Some(SPRITE_RACE));
        assert_eq!((p.style(), place(Some("0x12")).unwrap().style()), (STYLE_RACE, STYLE_STORE));
        for bad in ["", "0x", "0x0", "0x123456789", "0xZZ", "two words", "caf\u{e9}", &"a".repeat(65)] {
            assert!(place(Some(bad)).is_err(), "{bad:?}");
        }
        // It takes the place of a kind's own; a checkpoint has no say in its look.
        let start = mark(1.0, 2.0, 3.0, "start", None, Some("0x12")).unwrap();
        assert_eq!(start.sprite(), Some(0x12));
        assert!(mark(1.0, 2.0, 3.0, "next", None, Some("0x12")).is_err());
        assert!(mark(1.0, 2.0, 3.0, "finish", None, Some("0x12")).is_err());
    }

    #[test]
    fn a_mark_is_remade_only_when_its_icon_changes() {
        let (mut e, mut t) = (Mock::default(), RaceMarks::default());
        let at = |x, icon| mark(x, 0.0, 0.0, "place", Some("Bank"), Some(icon)).unwrap();
        t.reconcile(&[at(10.0, "0x1")], &mut e);
        t.reconcile(&[at(20.0, "0x1")], &mut e);
        assert_eq!((e.next, e.moved, e.removed), (1, 1, 0), "moved in place");
        t.reconcile(&[at(20.0, "0x2")], &mut e);
        assert_eq!((e.next, e.removed), (2, 1), "another icon, another blip");
    }

    #[test]
    fn a_passed_checkpoint_moves_the_marks_on_without_remaking_them() {
        let (mut e, mut t) = (Mock::default(), RaceMarks::default());
        t.reconcile(
            &[
                m(10.0, "next", "Checkpoint 1"),
                m(20.0, "after", "Checkpoint 2"),
            ],
            &mut e,
        );
        assert_eq!(e.next, 2);
        // Through checkpoint 1: the same two blips move up and are relabelled.
        t.reconcile(
            &[
                m(20.0, "next", "Checkpoint 2"),
                m(30.0, "after", "Checkpoint 3"),
            ],
            &mut e,
        );
        assert_eq!((e.next, e.moved, e.removed), (2, 2, 0));
        assert_eq!(e.labels[&1], "Checkpoint 2");
        // The last stretch: one mark, a different kind, so it is remade.
        t.reconcile(&[m(30.0, "finish", "Finish")], &mut e);
        assert_eq!((e.next, e.removed), (3, 2));
        assert_eq!(e.handles[&3], ([30.0, 0.0, 0.0], Kind::Finish));
        t.drop_all(&mut e);
        assert!(e.handles.is_empty());
    }

    #[test]
    fn a_checkpoint_that_cannot_move_is_remade_where_it_is_wanted() {
        let mut e = Mock { fixed: true, ..Mock::default() };
        let mut t = RaceMarks::default();
        t.reconcile(&[m(10.0, "next", "Checkpoint 1")], &mut e);
        t.reconcile(&[m(10.0, "next", "Checkpoint 1")], &mut e);
        assert_eq!((e.next, e.removed), (1, 0), "an unchanged mark is left alone");
        t.reconcile(&[m(20.0, "next", "Checkpoint 2")], &mut e);
        assert_eq!((e.next, e.removed), (2, 1));
        assert_eq!(e.handles[&2], ([20.0, 0.0, 0.0], Kind::Next));
    }

    #[test]
    fn a_blip_the_game_dropped_comes_back() {
        let (mut e, mut t) = (Mock::default(), RaceMarks::default());
        let want = [m(10.0, "next", "Checkpoint 1")];
        t.reconcile(&want, &mut e);
        e.handles.clear();
        t.reconcile(&want, &mut e);
        assert_eq!(e.next, 2);
        assert!(e.handles.contains_key(&2));
    }

    #[test]
    fn a_lock_holds_the_races_time_weather_and_traffic() {
        assert!(lock(24, 0, None, true).is_err());
        assert!(lock(12, 0, Some("snow"), true).is_err());
        let l = lock(21, 30, Some("Rain"), false).unwrap();
        assert_eq!(l.weather, crate::script_markers::joaat("rain"));
        // Every weather a race takes is one the game's direct path knows.
        for w in WEATHERS {
            assert!(crate::world::weather_index(crate::script_markers::joaat(w)).is_some(), "{w}");
        }
        let server = larp_net::World { hour: 9, minute: 5, second: 7, weather: 1, ambient: true, ..Default::default() };
        let _serial = crate::car_lights::serial_for_test();
        set_lock(Some(l));
        let w = locked(server);
        set_lock(None);
        assert_eq!((w.hour, w.minute, w.second, w.weather, w.ambient), (21, 30, 0, l.weather, false));
        assert_eq!(locked(server), server);
    }

    #[test]
    fn only_the_racer_at_the_wheel_is_seated() {
        let me = larp_mod_api::Guid { low: 1, high: 2 };
        let other = larp_mod_api::Guid { low: 3, high: 4 };
        assert!(drives(me, Some(Some(me))));
        assert!(!drives(me, Some(Some(other))), "a passenger, someone else driving");
        assert!(!drives(me, Some(None)), "a passenger, nobody at the wheel");
        assert!(!drives(me, None), "unreadable");
    }

    #[test]
    fn a_held_car_is_forgotten_only_once_thawed_or_gone() {
        assert!(let_go(Some(true), true));
        assert!(!let_go(Some(true), false), "the thaw failed: kept to try again");
        assert!(!let_go(None, false), "unknown whether it is there");
        assert!(let_go(Some(false), false), "gone");
    }

    #[test]
    fn a_race_without_traffic_shares_no_street_life() {
        assert!(shares_nothing(Some(false), Some(true), true), "a race without traffic");
        assert!(!shares_nothing(Some(true), Some(true), true), "a race with traffic shares as free roam does");
        assert!(!shares_nothing(None, Some(true), true), "no race");
        assert!(!shares_nothing(None, None, true), "not on a server");
    }

    #[test]
    fn a_server_without_ambient_life_shares_no_street_life() {
        // Its games clear their own cars (`sweeps`): shared, each was made
        // and removed again for everyone near.
        assert!(shares_nothing(None, Some(false), true), "free roam without ambient life");
        assert!(!shares_nothing(None, Some(false), false), "the story keeps its own");
        assert!(!shares_nothing(Some(true), Some(false), true), "a race that wants traffic");
    }

    #[test]
    fn only_the_checkpoint_to_drive_to_is_a_beam() {
        assert!(Kind::Next.beam() && Kind::Finish.beam());
        assert!(!Kind::After.beam() && !Kind::Grid.beam() && !Kind::Start.beam() && !Kind::Organizer.beam());
    }

    #[test]
    fn the_ground_is_only_what_is_found_close_under_a_mark() {
        assert!(ground_fits(5.5, 4.5));
        assert!(ground_fits(5.5, 6.4));
        assert!(!ground_fits(5.5, 0.0), "nothing loaded reads 0");
        assert!(!ground_fits(5.5, 7.0));
        assert!(!ground_fits(5.5, f32::NAN));
    }

    #[test]
    fn a_racer_is_put_back_only_with_a_point_and_not_twice_at_once() {
        // Out of the car they were seated in, or sent back: once there is a point.
        assert!(resets(true, false, true, false));
        assert!(resets(true, true, false, false));
        // Before GO there is none: put back in the car where it is.
        assert!(!resets(false, true, true, false));
        // In the car and not asked: nothing.
        assert!(!resets(true, false, false, false));
        // The last reset has not landed yet.
        assert!(!resets(true, true, true, true));
    }

    #[test]
    fn cars_are_cleared_in_a_race_without_traffic_or_with_ambient_off() {
        assert!(sweeps(Some(false), Some(true), true), "a race without traffic");
        assert!(!sweeps(Some(true), Some(false), true), "a race that wants traffic");
        assert!(sweeps(None, Some(false), true), "ambient = false");
        assert!(!sweeps(None, Some(false), false), "never in the story or while loading");
        assert!(!sweeps(None, Some(true), true));
        assert!(!sweeps(None, None, true), "not on a server");
    }

    #[test]
    fn the_sweep_says_why_it_is_off() {
        assert_eq!(sweep_off(None, Some(false), true), None);
        assert_eq!(sweep_off(Some(false), Some(true), false), None, "a race without traffic");
        assert_eq!(sweep_off(Some(true), Some(false), true), Some("a race with traffic"));
        assert_eq!(sweep_off(None, None, true), Some("no world from a server yet"));
        assert_eq!(sweep_off(None, Some(true), true), Some("the server's ambient is on"));
        assert_eq!(sweep_off(None, Some(false), false), Some("story mode, or the screen is faded"));
    }

    #[test]
    fn a_vehicle_goes_only_when_every_read_agrees() {
        assert_eq!(stays_by_reads(Some(false), Some(6), Some(true)), None, "parked or moving traffic");
        assert_eq!(stays_by_reads(Some(false), Some(2), Some(true)), None);
        assert_eq!(stays_by_reads(Some(true), Some(6), Some(true)), Some(Stay::Mission));
        assert_eq!(stays_by_reads(None, Some(6), Some(true)), Some(Stay::Unread));
        assert_eq!(stays_by_reads(Some(false), None, Some(true)), Some(Stay::Unread));
        assert_eq!(stays_by_reads(Some(false), Some(7), Some(true)), Some(Stay::Type), "a player's");
        assert_eq!(stays_by_reads(Some(false), Some(8), Some(true)), Some(Stay::Type), "a script's");
        assert_eq!(stays_by_reads(Some(false), Some(0), Some(true)), Some(Stay::Type), "unknown");
        assert_eq!(stays_by_reads(Some(false), Some(6), Some(false)), Some(Stay::Rider), "a player or a copy aboard");
        assert_eq!(stays_by_reads(Some(false), Some(6), None), Some(Stay::Unread), "a seat not read");
    }

    #[test]
    fn the_sweep_backs_off_a_model_the_game_keeps_making() {
        let t = Instant::now();
        let mut c = Churn::default();
        for i in 0..MODEL_AGAIN - 1 {
            assert!(c.cleared(t + Duration::from_secs(i as u64), 7).is_empty());
        }
        assert!(!c.rests(7, t));
        let said = c.cleared(t + Duration::from_secs(10), 7);
        assert_eq!(said.len(), 1, "said once");
        assert!(c.rests(7, t + Duration::from_secs(10)));
        assert!(!c.rests(8, t + Duration::from_secs(10)), "only that model");
        assert!(c.cleared(t + Duration::from_secs(11), 7).is_empty(), "not said again");
        assert!(!c.rests(7, t + Duration::from_secs(10) + MODEL_REST));
        c.forget_old(t + CHURN_WINDOW + Duration::from_secs(20));
        assert!(c.clears.is_empty(), "the window forgets");
    }

    #[test]
    fn the_sweep_pauses_when_too_many_come_back() {
        let t = Instant::now();
        let mut c = Churn::default();
        for i in 0..RATE_MOST - 1 {
            c.cleared(t, i as u64);
        }
        assert_eq!(c.paused(t), None);
        assert!(c.cleared(t, 9999).iter().any(|l| l.contains("no clearing")));
        assert_eq!(c.paused(t), Some(PAUSE));
        c.forget_old(t + PAUSE);
        assert_eq!(c.paused(t + PAUSE), None, "resumes");
    }

    #[test]
    fn new_vehicles_are_counted_from_the_second_look() {
        let t = Instant::now();
        let g = |low| larp_mod_api::Guid { low, high: 1 };
        let mut c = Churn::default();
        c.look(t, [g(1), g(2)].into_iter().collect());
        c.look(t, [g(2), g(3), g(4)].into_iter().collect());
        assert_eq!(c.line(t), "last 60 s: 2 new vehicles within 300 m, 0 cleared");
    }

    #[test]
    fn the_sweep_report_counts_what_stayed() {
        let t = Instant::now();
        assert_eq!(SweepNote::default().line(t), "no look yet");
        let mut note = SweepNote { at: Some(t), near: 5, cleared: 2, later: 0, ..SweepNote::default() };
        note.stay(Stay::Shared, None);
        note.stay(Stay::Type, Some(7));
        note.stay(Stay::Type, Some(7));
        assert_eq!(note.line(t), "last look 0.0 s ago: 5 within 300 m, 2 cleared, 0 for the next look; stayed: shared 1, type 2 (types 7x2)");
        let counting = SweepNote { at: Some(t), near: 9, counting: true, ..SweepNote::default() };
        assert_eq!(counting.line(t), "last look 0.0 s ago: 9 within 300 m, none cleared (deleting the game's own is off; `clearing on` to test it)");
    }

    #[test]
    fn only_the_games_own_vehicles_are_cleared() {
        assert!(games_own(Some(2)));
        assert!(games_own(Some(5)));
        assert!(!games_own(Some(7)), "a player's");
        assert!(!games_own(Some(8)), "a script's");
        assert!(!games_own(Some(0)), "unknown");
        assert!(!games_own(None));
    }

    #[test]
    fn only_the_races_cars_are_ghosts_once_the_script_says_which() {
        let race: std::collections::HashSet<u32> = [4, 9].into_iter().collect();
        assert!(may_ghost(Some(&race), 9));
        assert!(!may_ghost(Some(&race), 5), "a car not in the race stays solid");
        assert!(may_ghost(None, 5), "a script from before names none");
    }

    #[test]
    fn a_ghost_stays_one_until_the_cars_are_apart() {
        // On: every other car, wherever it is.
        assert!(stays_ghost(true, false, Some(50.0)));
        assert!(stays_ghost(true, false, None));
        // Off: only while still inside ours (or where it is is unknown).
        assert!(stays_ghost(false, true, Some(2.0)));
        assert!(stays_ghost(false, true, None));
        assert!(!stays_ghost(false, true, Some(APART + 0.5)));
        // Let go of once: cars that come close hit each other.
        assert!(!stays_ghost(false, false, Some(2.0)));
        assert!(!stays_ghost(false, false, None));
        // A car seated, then forgotten, makes nothing solid it did not ghost.
        let mut c = RaceCar::default();
        c.seat(Some(7));
        assert!(c.report().contains("object 7") && c.report().contains("seating true"));
        c.seat(None);
        assert!(c.report().contains("none") && c.report().contains("seating false"));
    }

    #[test]
    fn at_most_max_marks() {
        let (mut e, mut t) = (Mock::default(), RaceMarks::default());
        let want: Vec<Mark> = (0..MAX_MARKS + 5)
            .map(|i| m(i as f32 * 10.0, "after", "x"))
            .collect();
        t.reconcile(&want, &mut e);
        assert_eq!(e.handles.len(), MAX_MARKS);
    }
}
