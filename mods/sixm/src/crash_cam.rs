//! Online, no cinematic camera cuts in by itself: a car crash no longer cuts
//! to the game's crash camera, so a race goes on from behind the car, and
//! standing still or sitting in a parked car no longer starts the game's
//! idle camera (black bars, the view pulled back and drifting). The
//! player's own cinematic view still works, and offline both show as before.
//!
//! The camera director (the pointer at title+0x98C1478) asks each of its
//! camera contexts every frame whether it wants to show (title+0x50696F0,
//! the list at +280h, its count at +27Ch). A context that wants to show sets
//! bit 1 of its flags (+34h) and becomes the camera that shows; bit 8 says
//! it shows without the cinematic button. Traced 2026-12-14 by crashing a
//! car: the crash camera is the context whose settings (what the context
//! points at first) begin with the hash 8EDAEADB, and it was the only one
//! to set bit 8 while driving. Bit 4 of the director's +3F6h is the
//! player's own cinematic view, which the button toggles. The director's
//! +290h names the context that showed the frame before.
//!
//! The director's test of a context's flags (title+0x50697FF) is hooked.
//! While online, and unless the player turned the cinematic view on, it
//! clears a context's bits 1 and 8, so the director passes it by, when:
//! - it is the crash camera and asks to show by itself (bit 8); or
//! - the player has given no input for [`IDLE_AFTER`] (keyboard, mouse or
//!   pad), and the context asks to show (bit 1 or 8) without being the one
//!   that showed the frame before. Nobody pressed anything, so no camera
//!   can be starting for the player; this is the game's idle camera, on
//!   foot or in a vehicle. The idle camera's own context hash is not known
//!   (not traced yet), so it is not named: any camera that would start
//!   while the player is idle is kept off. A camera the player chose, such
//!   as a first-person view in a car, starts on a key press, so it is not
//!   idle then, and once it shows it is left alone.
//! The hook writes the hash of the last context it kept off to its page, so
//! `crashcam` and the log say which camera it was.
//!
//! sixm can be replaced while the game runs (`update now`, a reload). The
//! hook stays and keeps reading the page the copy before made, so a new copy
//! finds that page in the hook and goes on with it; a copy unloading clears
//! its answer, so every camera shows again if none comes back. A hook left
//! by an older build that kept only the crash camera off is driven as it
//! is: the idle camera is kept off from the next start of the game.

use larp_mod_api::{Mod, RawPad};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const IMAGE: &[u8] = b"larp-image-b99f876b74d4a77f.dll\0";
/// The director's test of a context's flags: `mov al,[rdi+34h]; test al,1;
/// jne`, then `test al,8; je`, then `cmp [rsi+290h],rdi` (`rdi` the context,
/// `rsi` the director). Nothing jumps into these 18 bytes.
const TEST_AT: usize = 0x506_97FF;
const TEST_EXPECT: [u8; 18] = [
    0x8A, 0x47, 0x34, 0xA8, 0x01, 0x75, 0x2B, 0xA8, 0x08, 0x74, 0x0D, 0x48, 0x39, 0xBE, 0x90, 0x02,
    0x00, 0x00,
];
/// Where those instructions go on: the context shows; it showed the frame
/// before (the `je` after the `cmp`); the next context.
const SHOWS: usize = 0x506_9831;
const SHOWED_BEFORE: usize = 0x506_98B9;
const NEXT: usize = 0x506_9817;
/// The crash camera's hash, the first word of its context's settings.
pub(crate) const CRASH: u32 = 0x8EDA_EADB;

/// In the hook's page: frames a camera was kept off, the hash of the last
/// camera kept off, then the byte that says to keep cameras off and the
/// byte that says the player is idle.
const KEPT_OFF: usize = 0;
const LAST: usize = 4;
const KEEP: usize = 0x800;
const IDLE: usize = 0x801;

/// After this long without any input the player is idle, and no camera may
/// start by itself. Well under the time the game waits before its idle
/// camera (not measured in this title; tens of seconds in the series), and
/// long enough that a camera the player asks for always comes with input.
const IDLE_AFTER: Duration = Duration::from_secs(10);
/// A stick or trigger that moves less than this is drift, not input.
const PAD_MOVE: f32 = 0.25;

/// Which code the hook runs.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Rule {
    /// Older builds': only the crash camera is kept off.
    CrashOnly,
    /// The crash camera, and any camera that starts while the player is idle.
    Idle,
}

/// The page the hook counts in and reads `KEEP` from (0 before it is in).
static PAGE: AtomicUsize = AtomicUsize::new(0);
/// Whether the hook in is an older build's, which keeps only the crash camera off.
static CRASH_ONLY: AtomicBool = AtomicBool::new(false);
/// Frames kept off as of the last tick, to log each time a camera is kept off once.
static SEEN: AtomicUsize = AtomicUsize::new(0);

struct State {
    /// When a frame was last kept off.
    last: Option<Instant>,
    /// Each camera kept off, and for how many frames.
    by_camera: Vec<(u32, usize)>,
    /// The pad as it was when it last moved, and when.
    pad: Option<(RawPad, Instant)>,
}

static STATE: Mutex<State> = Mutex::new(State {
    last: None,
    by_camera: Vec::new(),
    pad: None,
});

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// A camera asks every frame or so while it wants to show; a frame kept off
/// after this long without one is a new time it was kept off.
const APART: Duration = Duration::from_secs(1);

/// Whether a frame kept off now starts a new time, `since` the last one.
fn starts_anew(since: Option<Duration>) -> bool {
    since.is_none_or(|gap| gap >= APART)
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetModuleHandleA(name: *const u8) -> usize;
    fn VirtualAlloc(at: *const core::ffi::c_void, len: usize, kind: u32, protect: u32) -> *mut u8;
    fn GetTickCount() -> u32;
    #[cfg(test)]
    fn VirtualFree(at: *mut u8, len: usize, kind: u32) -> i32;
}

#[repr(C)]
struct LastInput {
    size: u32,
    time: u32,
}

#[link(name = "user32")]
unsafe extern "system" {
    fn GetLastInputInfo(info: *mut LastInput) -> i32;
}

fn base() -> Option<usize> {
    // SAFETY: a lookup of a loaded module by a NUL-terminated name.
    Some(unsafe { GetModuleHandleA(IMAGE.as_ptr()) }).filter(|&b| b != 0)
}

/// Whether cameras are kept off: online, in free roam, and not while the
/// game is switching mode or loading the save again.
pub fn keeps_off(joined: bool, story: bool, switching: bool) -> bool {
    joined && !story && !switching
}

/// How long ago the last key press or mouse move was, if Windows says.
fn since_keys() -> Option<Duration> {
    let mut info = LastInput { size: 8, time: 0 };
    // SAFETY: a call with a sized struct of our own.
    let ok = unsafe { GetLastInputInfo(&mut info) } != 0;
    // SAFETY: no arguments.
    let now = unsafe { GetTickCount() };
    ok.then(|| Duration::from_millis(u64::from(now.wrapping_sub(info.time))))
}

/// Whether the pad `now` differs from `was` by more than drift.
fn pad_moved(was: &RawPad, now: &RawPad) -> bool {
    let axes = |p: &RawPad| {
        [
            p.left_trigger,
            p.right_trigger,
            p.left_x,
            p.left_y,
            p.right_x,
            p.right_y,
        ]
    };
    was.connected != now.connected
        || was.buttons != now.buttons
        || axes(was)
            .iter()
            .zip(axes(now))
            .any(|(a, b)| (a - b).abs() > PAD_MOVE)
}

/// Whether the player is idle: no key, mouse or pad input for `IDLE_AFTER`.
/// Not idle when Windows can't say.
fn idle(keys: Option<Duration>, pad: Option<Duration>) -> bool {
    keys.is_some_and(|k| k >= IDLE_AFTER) && pad.is_none_or(|p| p >= IDLE_AFTER)
}

/// How long since the pad last moved (none without a pad).
fn since_pad(m: &Mod) -> Option<Duration> {
    let now = crate::pad_source::sample(m)?;
    let mut s = state();
    if let Some((was, at)) = &s.pad
        && !pad_moved(was, &now)
    {
        return Some(at.elapsed());
    }
    s.pad = Some((now, Instant::now()));
    Some(Duration::ZERO)
}

/// Where the hook goes back into the title.
#[derive(Clone, Copy)]
struct Back {
    shows: usize,
    showed_before: usize,
    next: usize,
}

fn backs(base: usize) -> Back {
    Back {
        shows: base + SHOWS,
        showed_before: base + SHOWED_BEFORE,
        next: base + NEXT,
    }
}

/// The hook's code, run with `rdi` the context and `rsi` the director. If
/// the byte at `page + KEEP` is set and the player's cinematic view is off,
/// it keeps a context off as the module says (`rule`): clears its bits 1
/// and 8, counts the frame and (`Rule::Idle`) notes its hash. Then it runs
/// the instructions it replaced. `rax` is the title's to overwrite here (it
/// is loaded again before it is read); `rcx` is kept.
fn stub(page: usize, back: Back, rule: Rule) -> Vec<u8> {
    let mut s = Vec::new();
    s.push(0x51); // push rcx
    s.extend_from_slice(&[0x48, 0xB9]); // mov rcx, page
    s.extend_from_slice(&(page as u64).to_le_bytes());
    s.extend_from_slice(&[0x80, 0xB9]); // cmp byte [rcx+KEEP], 0
    s.extend_from_slice(&(KEEP as u32).to_le_bytes());
    s.push(0x00);
    let off = jump_from(&mut s, 0x74); // je as_it_was
    let mut to_as_it_was = vec![off];
    match rule {
        Rule::CrashOnly => {
            // As older builds put it in, byte for byte, so it is found again.
            s.extend_from_slice(&[0x48, 0x8B, 0x07]); // mov rax, [rdi]: its settings
            s.extend_from_slice(&[0x48, 0x85, 0xC0]); // test rax, rax
            to_as_it_was.push(jump_from(&mut s, 0x74)); // je as_it_was
            s.extend_from_slice(&[0x81, 0x38]); // cmp dword [rax], CRASH
            s.extend_from_slice(&CRASH.to_le_bytes());
            to_as_it_was.push(jump_from(&mut s, 0x75)); // jne as_it_was
            s.extend_from_slice(&[0xF6, 0x47, 0x34, 0x08]); // test byte [rdi+34h], 8
            to_as_it_was.push(jump_from(&mut s, 0x74)); // je as_it_was
            s.extend_from_slice(&[0xF6, 0x86, 0xF6, 0x03, 0x00, 0x00, 0x04]); // test byte [rsi+3F6h], 4
            to_as_it_was.push(jump_from(&mut s, 0x75)); // jne as_it_was
        }
        Rule::Idle => {
            s.extend_from_slice(&[0xF6, 0x86, 0xF6, 0x03, 0x00, 0x00, 0x04]); // test byte [rsi+3F6h], 4
            to_as_it_was.push(jump_from(&mut s, 0x75)); // jne as_it_was: the player's view
            s.extend_from_slice(&[0x48, 0x8B, 0x07]); // mov rax, [rdi]: its settings
            s.extend_from_slice(&[0x48, 0x85, 0xC0]); // test rax, rax
            to_as_it_was.push(jump_from(&mut s, 0x74)); // je as_it_was
            s.extend_from_slice(&[0x8B, 0x00]); // mov eax, [rax]: its hash
            s.push(0x3D); // cmp eax, CRASH
            s.extend_from_slice(&CRASH.to_le_bytes());
            let other = jump_from(&mut s, 0x75); // jne other
            s.extend_from_slice(&[0xF6, 0x47, 0x34, 0x08]); // test byte [rdi+34h], 8
            to_as_it_was.push(jump_from(&mut s, 0x74)); // je as_it_was
            let crash = jump_from(&mut s, 0xEB); // jmp keep_off
            land(&mut s, other); // other:
            s.extend_from_slice(&[0x80, 0xB9]); // cmp byte [rcx+IDLE], 0
            s.extend_from_slice(&(IDLE as u32).to_le_bytes());
            s.push(0x00);
            to_as_it_was.push(jump_from(&mut s, 0x74)); // je as_it_was: not idle
            s.extend_from_slice(&[0xF6, 0x47, 0x34, 0x09]); // test byte [rdi+34h], 9
            to_as_it_was.push(jump_from(&mut s, 0x74)); // je as_it_was: it doesn't ask
            s.extend_from_slice(&[0x48, 0x39, 0xBE, 0x90, 0x02, 0x00, 0x00]); // cmp [rsi+290h], rdi
            to_as_it_was.push(jump_from(&mut s, 0x74)); // je as_it_was: it shows already
            land(&mut s, crash); // keep_off:
            s.extend_from_slice(&[0x89, 0x41, LAST as u8]); // mov [rcx+LAST], eax
        }
    }
    s.extend_from_slice(&[0xF0, 0x80, 0x67, 0x34, 0xF6]); // lock and byte [rdi+34h], ~9
    s.extend_from_slice(&[0xF0, 0xFF, 0x01]); // lock inc dword [rcx+KEPT_OFF]
    for at in to_as_it_was {
        land(&mut s, at); // as_it_was:
    }
    s.push(0x59); // pop rcx
    s.extend_from_slice(&[0x8A, 0x47, 0x34]); // mov al, [rdi+34h]
    s.extend_from_slice(&[0xA8, 0x01]); // test al, 1
    let quiet = jump_from(&mut s, 0x74); // je quiet
    s.extend_from_slice(&crate::crashfix::jump(back.shows));
    land(&mut s, quiet); // quiet:
    s.extend_from_slice(&[0xA8, 0x08]); // test al, 8
    let next = jump_from(&mut s, 0x74); // je next
    s.extend_from_slice(&[0x48, 0x39, 0xBE, 0x90, 0x02, 0x00, 0x00]); // cmp [rsi+290h], rdi
    let next_too = jump_from(&mut s, 0x75); // jne next
    s.extend_from_slice(&crate::crashfix::jump(back.showed_before));
    land(&mut s, next); // next:
    land(&mut s, next_too);
    s.extend_from_slice(&crate::crashfix::jump(back.next));
    s
}

/// A short jump (`op`) whose target is set by `land`; where its offset is.
fn jump_from(s: &mut Vec<u8>, op: u8) -> usize {
    s.extend_from_slice(&[op, 0]);
    s.len() - 1
}

/// The short jump at `at` lands here.
fn land(s: &mut [u8], at: usize) {
    let distance = s.len() - (at + 1);
    s[at] = u8::try_from(distance)
        .ok()
        .filter(|&d| d < 0x80)
        .expect("a short jump");
}

/// The page of the hook at `at` and the code it runs, if it is this
/// module's: a jump to code that is the stub made for that page, this
/// build's or an older build's. After a reload it is the copy before's.
fn ours(at: usize, back: Back) -> Option<(usize, Rule)> {
    let mut code = [0u8; 14];
    if !crate::pool::copy(at, &mut code) || code[..6] != [0xFF, 0x25, 0, 0, 0, 0] {
        return None;
    }
    let to = u64::from_le_bytes(code[6..].try_into().ok()?) as usize;
    // `push rcx; mov rcx, page`.
    let mut head = [0u8; 11];
    if !crate::pool::copy(to, &mut head) || head[..3] != [0x51, 0x48, 0xB9] {
        return None;
    }
    let page = u64::from_le_bytes(head[3..].try_into().ok()?) as usize;
    if !crate::pool::readable(page, 4096) {
        return None;
    }
    [Rule::Idle, Rule::CrashOnly].into_iter().find_map(|rule| {
        let want = stub(page, back, rule);
        let mut now = vec![0u8; want.len()];
        (crate::pool::copy(to, &mut now) && now == want).then_some((page, rule))
    })
}

/// Puts the hook in at `at`, or finds the one a copy before this left in:
/// the page it reads, the code it runs, and whether it was put in now; or
/// why there is none.
fn hook(at: usize, back: Back) -> Result<(usize, Rule, bool), String> {
    if let Some((page, rule)) = ours(at, back) {
        return Ok((page, rule, false));
    }
    let mut head = [0u8; 2];
    if crate::pool::copy(at, &mut head) && head == [0xFF, 0x25] {
        return Err("another hook is in there (from an older sixm?)".into());
    }
    // SAFETY: a new page of our own for the hook's count and bytes.
    let page = unsafe { VirtualAlloc(std::ptr::null(), 4096, 0x3000, 0x04) } as usize;
    if page == 0 {
        return Err("no memory for the hook".into());
    }
    let code = stub(page, back, Rule::Idle);
    let put = crate::crashfix::install("crash camera", at, &TEST_EXPECT, TEST_EXPECT.len(), &code);
    // Only a hook that reads this page counts as in.
    match ours(at, back) {
        Some((read, rule)) if read == page => Ok((page, rule, true)),
        // The page stays: not finding the hook again is no proof that the
        // title doesn't run it. Its byte is 0, so it changes nothing then.
        _ => Err(put),
    }
}

/// The title's base, if this is the build these addresses are for: the
/// director's test is there, or this module's hook, which only goes in over
/// it. Only reads.
pub(crate) fn confirmed() -> Option<usize> {
    let base = base()?;
    let mut code = [0u8; TEST_EXPECT.len()];
    let test = crate::pool::copy(base + TEST_AT, &mut code) && code == TEST_EXPECT;
    (test || ours(base + TEST_AT, backs(base)).is_some()).then_some(base)
}

/// Puts the hook in, once, on this build of the title only.
pub fn start(m: &Mod) {
    let Some(base) = base() else {
        return m.log("crashcam: another build of the title; the crash and idle cameras show online");
    };
    match hook(base + TEST_AT, backs(base)) {
        Ok((page, rule, new)) => {
            SEEN.store(kept_off(page), Ordering::Relaxed);
            CRASH_ONLY.store(rule == Rule::CrashOnly, Ordering::Relaxed);
            PAGE.store(page, Ordering::Release);
            m.log(match (rule, new) {
                (Rule::Idle, true) => {
                    "crashcam: the crash and idle cameras are kept off online: the hook is in"
                }
                (Rule::Idle, false) => {
                    "crashcam: the crash and idle cameras are kept off online: the hook from before the reload is in, and used again"
                }
                (Rule::CrashOnly, _) => {
                    "crashcam: the crash camera is kept off online by an older build's hook, used again; the idle camera is kept off from the next start of the game"
                }
            });
        }
        Err(why) => m.log(&format!(
            "crashcam: the crash and idle cameras show online: {why}"
        )),
    }
}

/// On unload: every camera shows again, unless a new copy says otherwise.
pub fn stop() {
    let page = PAGE.swap(0, Ordering::AcqRel);
    if page != 0 {
        set(page + KEEP, false);
        set(page + IDLE, false);
    }
}

/// Sets a byte of the hook's page.
fn set(at: usize, on: bool) {
    // SAFETY: a byte of the hook's page, which stays; the hook only reads it.
    unsafe { std::ptr::write_volatile(at as *mut u8, on as u8) };
}

fn is_set(at: usize) -> bool {
    // SAFETY: as above.
    unsafe { std::ptr::read_volatile(at as *const u8) != 0 }
}

/// A word of the hook's page.
fn word(at: usize) -> u32 {
    // SAFETY: the hook's page, which stays.
    unsafe { std::ptr::read_volatile(at as *const u32) }
}

/// The frames the hook kept a camera off.
fn kept_off(page: usize) -> usize {
    word(page + KEPT_OFF) as usize
}

/// Adds `frames` kept off for `camera`.
fn count(by_camera: &mut Vec<(u32, usize)>, camera: u32, frames: usize) {
    match by_camera.iter_mut().find(|(c, _)| *c == camera) {
        Some((_, n)) => *n += frames,
        None => by_camera.push((camera, frames)),
    }
}

/// What the log says when a camera is kept off.
fn kept_off_line(camera: u32) -> String {
    if camera == CRASH {
        "crashcam: a crash; the crash camera was kept off".into()
    } else {
        format!("crashcam: camera {camera:08X} tried to start while you were idle; it was kept off")
    }
}

/// Each frame: says whether to keep cameras off and whether the player is
/// idle, and logs each time a camera is kept off, once, as it starts.
pub fn tick(m: &Mod) {
    let page = PAGE.load(Ordering::Acquire);
    if page == 0 {
        return;
    }
    set(
        page + KEEP,
        keeps_off(
            crate::net::joined(),
            crate::story::active(m),
            crate::modeswitch::busy(),
        ),
    );
    set(page + IDLE, idle(since_keys(), since_pad(m)));
    let now = kept_off(page);
    let before = SEEN.swap(now, Ordering::Relaxed);
    if before == now {
        return;
    }
    // An older build's hook doesn't note the camera; it keeps only the crash camera off.
    let camera = if CRASH_ONLY.load(Ordering::Relaxed) {
        CRASH
    } else {
        word(page + LAST)
    };
    let mut s = state();
    count(&mut s.by_camera, camera, now.wrapping_sub(before));
    if starts_anew(s.last.map(|at| at.elapsed())) {
        m.log(&kept_off_line(camera));
    }
    s.last = Some(Instant::now());
}

/// `crashcam` (and `idlecam` alone): whether the hook is in, keeps cameras
/// off now, whether the player counts as idle, and which cameras it kept
/// off for how many frames.
pub fn command(m: &Mod) -> Result<String, String> {
    let page = PAGE.load(Ordering::Acquire);
    let line = if page == 0 {
        "crashcam: the hook is not in; the crash and idle cameras show".to_owned()
    } else {
        let by: Vec<String> = state()
            .by_camera
            .iter()
            .map(|(c, n)| {
                let what = if *c == CRASH { " (crash)" } else { "" };
                format!("{c:08X}{what} {n}")
            })
            .collect();
        format!(
            "crashcam: hook in ({}); keeping cameras off now {} (online only); you are idle {}; frames kept off so far {}{}",
            if CRASH_ONLY.load(Ordering::Relaxed) {
                "an older build's: the crash camera only, until the game restarts"
            } else {
                "the crash camera, and any camera starting while you are idle"
            },
            is_set(page + KEEP),
            is_set(page + IDLE),
            kept_off(page),
            if by.is_empty() {
                String::new()
            } else {
                format!("; by camera: {}", by.join(", "))
            }
        )
    };
    m.log(&line);
    Ok(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_game_online_in_free_roam_keeps_the_crash_camera_off() {
        assert!(keeps_off(true, false, false));
        assert!(!keeps_off(false, false, false), "not joined");
        assert!(!keeps_off(true, true, false), "story mode");
        assert!(!keeps_off(true, false, true), "switching mode");
    }

    #[test]
    fn a_camera_kept_off_is_logged_once_however_often_it_asks() {
        assert!(starts_anew(None), "the first");
        assert!(
            !starts_anew(Some(Duration::from_millis(33))),
            "the same crash"
        );
        assert!(starts_anew(Some(Duration::from_secs(5))), "another");
    }

    #[test]
    fn the_player_is_idle_only_without_keys_mouse_or_pad_for_a_while() {
        let long = Some(IDLE_AFTER + Duration::from_secs(1));
        let short = Some(Duration::from_secs(2));
        assert!(idle(long, None), "no pad");
        assert!(idle(long, long));
        assert!(!idle(short, None), "a key or the mouse");
        assert!(!idle(long, short), "the pad");
        assert!(!idle(None, long), "Windows can't say");
    }

    #[test]
    fn a_pad_moves_on_a_button_or_more_than_drift() {
        let still = RawPad {
            connected: 1,
            ..RawPad::default()
        };
        let drift = RawPad {
            left_x: 0.1,
            right_y: -0.2,
            ..still
        };
        assert!(!pad_moved(&still, &drift));
        assert!(pad_moved(&still, &RawPad { left_y: 0.6, ..still }));
        assert!(pad_moved(&still, &RawPad { right_trigger: 1.0, ..still }));
        assert!(pad_moved(&still, &RawPad { buttons: 0x4, ..still }));
        assert!(pad_moved(&still, &RawPad::default()), "unplugged");
    }

    #[test]
    fn frames_are_counted_by_camera() {
        let mut by = Vec::new();
        count(&mut by, CRASH, 3);
        count(&mut by, 0x1234_5678, 5);
        count(&mut by, CRASH, 2);
        assert_eq!(by, vec![(CRASH, 5), (0x1234_5678, 5)]);
        assert!(kept_off_line(CRASH).contains("crash camera"));
        assert!(kept_off_line(0x1234_5678).contains("12345678"));
    }

    /// A context as the director sees it: its settings, then the rest, with
    /// its flags at +34h.
    #[repr(C)]
    struct Context {
        settings: *const u32,
        rest: [u8; 0x40],
    }

    /// Runs the hook's code for a context with `hash` and `flags`, under
    /// `director` (which, if `showed_before`, names it as the camera that
    /// showed the frame before), as the title would. Where it went back
    /// (1 shows, 2 showed before, 3 the next context) and its flags after.
    fn run(
        page: &mut [u8],
        hash: u32,
        flags: u8,
        director: &mut [u8],
        showed_before: bool,
    ) -> (u64, u8) {
        run_rule(Rule::Idle, page, hash, flags, director, showed_before)
    }

    fn run_rule(
        rule: Rule,
        page: &mut [u8],
        hash: u32,
        flags: u8,
        director: &mut [u8],
        showed_before: bool,
    ) -> (u64, u8) {
        let settings = [hash, 0, 0, 0];
        let mut context = Context {
            settings: settings.as_ptr(),
            rest: [0; 0x40],
        };
        context.rest[0x34 - 8] = flags;
        let at = &mut context as *mut Context as usize;
        let before = if showed_before { at } else { 0 };
        director[0x290..0x298].copy_from_slice(&(before as u64).to_le_bytes());
        // SAFETY: executable memory of our own for the stub, the places it
        // goes back to (each sets eax and returns) and a caller that sets
        // rdi and rsi around it, as the title has them.
        unsafe {
            let code = VirtualAlloc(std::ptr::null(), 4096, 0x3000, 0x40);
            assert!(!code.is_null());
            let base = code as usize;
            for (i, pad) in [0x800usize, 0x810, 0x820].into_iter().enumerate() {
                let back = [0xB8, i as u8 + 1, 0, 0, 0, 0xC3]; // mov eax, n; ret
                std::ptr::copy_nonoverlapping(back.as_ptr(), code.add(pad), back.len());
            }
            let back = Back {
                shows: base + 0x800,
                showed_before: base + 0x810,
                next: base + 0x820,
            };
            let hook = stub(page.as_mut_ptr() as usize, back, rule);
            assert!(hook.len() < 0x700);
            std::ptr::copy_nonoverlapping(hook.as_ptr(), code.add(0x100), hook.len());
            // push rsi; push rdi; mov rdi, rcx; mov rsi, rdx; mov rax, hook;
            // call rax; pop rdi; pop rsi; ret
            let mut caller = vec![0x56, 0x57, 0x48, 0x89, 0xCF, 0x48, 0x89, 0xD6, 0x48, 0xB8];
            caller.extend_from_slice(&((base + 0x100) as u64).to_le_bytes());
            caller.extend_from_slice(&[0xFF, 0xD0, 0x5F, 0x5E, 0xC3]);
            std::ptr::copy_nonoverlapping(caller.as_ptr(), code, caller.len());
            let call =
                std::mem::transmute::<*mut u8, extern "system" fn(usize, usize) -> u64>(code);
            let went = call(at, director.as_mut_ptr() as usize);
            VirtualFree(code, 0, 0x8000);
            (went, context.rest[0x34 - 8])
        }
    }

    #[test]
    fn the_hook_keeps_only_the_crash_camera_off_and_only_when_asked() {
        let other = 0x5B52_79AC;
        let mut page = vec![0u8; 4096];
        let mut director = vec![0u8; 0x400];
        // Offline: the crash camera shows.
        assert_eq!(run(&mut page, CRASH, 0x19, &mut director, false), (1, 0x19));
        page[KEEP] = 1;
        // Online: it is passed by, and the frame counted.
        assert_eq!(run(&mut page, CRASH, 0x19, &mut director, false), (3, 0x10));
        assert_eq!(page[KEPT_OFF], 1);
        // Another context, and the crash camera asked for by the cinematic
        // view: as before.
        assert_eq!(run(&mut page, other, 0x19, &mut director, false), (1, 0x19));
        assert_eq!(run(&mut page, CRASH, 0x05, &mut director, false), (1, 0x05));
        // The player's own cinematic view on: as before.
        director[0x3F6] = 0x04;
        assert_eq!(run(&mut page, CRASH, 0x19, &mut director, false), (1, 0x19));
        assert_eq!(page[KEPT_OFF], 1);
        director[0x3F6] = 0;
        assert_eq!(&page[LAST..LAST + 4], &CRASH.to_le_bytes(), "noted");
    }

    #[test]
    fn while_the_player_is_idle_no_camera_starts_by_itself() {
        let idle_cam = 0x5B52_79AC;
        let mut page = vec![0u8; 4096];
        let mut director = vec![0u8; 0x400];
        page[KEEP] = 1;
        page[IDLE] = 1;
        // A camera that asks to show, by itself or not, is passed by and noted.
        assert_eq!(run(&mut page, idle_cam, 0x19, &mut director, false), (3, 0x10));
        assert_eq!(run(&mut page, idle_cam, 0x01, &mut director, false), (3, 0x00));
        assert_eq!(page[KEPT_OFF], 2);
        assert_eq!(&page[LAST..LAST + 4], &idle_cam.to_le_bytes());
        // One that already shows (a view the player chose) is left alone.
        assert_eq!(run(&mut page, idle_cam, 0x08, &mut director, true), (2, 0x08));
        assert_eq!(run(&mut page, idle_cam, 0x09, &mut director, true), (1, 0x09));
        // One that doesn't ask: as before.
        assert_eq!(run(&mut page, idle_cam, 0x00, &mut director, false), (3, 0x00));
        // The player's own cinematic view on: as before.
        director[0x3F6] = 0x04;
        assert_eq!(run(&mut page, idle_cam, 0x19, &mut director, false), (1, 0x19));
        director[0x3F6] = 0;
        // Not idle, or offline: as before.
        page[IDLE] = 0;
        assert_eq!(run(&mut page, idle_cam, 0x19, &mut director, false), (1, 0x19));
        page[IDLE] = 1;
        page[KEEP] = 0;
        assert_eq!(run(&mut page, idle_cam, 0x19, &mut director, false), (1, 0x19));
        assert_eq!(page[KEPT_OFF], 2);
    }

    #[test]
    fn an_older_builds_hook_keeps_only_the_crash_camera_off() {
        let mut page = vec![0u8; 4096];
        let mut director = vec![0u8; 0x400];
        page[KEEP] = 1;
        page[IDLE] = 1;
        let mut go = |hash, flags| {
            run_rule(Rule::CrashOnly, &mut page, hash, flags, &mut director, false)
        };
        assert_eq!(go(CRASH, 0x19), (3, 0x10));
        assert_eq!(go(0x5B52_79AC, 0x19), (1, 0x19));
        assert_eq!(page[KEPT_OFF], 1);
    }

    #[test]
    fn the_hook_does_what_the_instructions_it_replaced_did() {
        let mut page = vec![0u8; 4096];
        let mut director = vec![0u8; 0x400];
        for (keep, rule) in [(0, Rule::Idle), (1, Rule::Idle), (1, Rule::CrashOnly)] {
            page[KEEP] = keep;
            let mut go = |flags, before| {
                run_rule(rule, &mut page, 0x5B52_79AC, flags, &mut director, before).0
            };
            assert_eq!(go(0x01, false), 1, "it wants to show");
            assert_eq!(go(0x00, true), 3, "it does not");
            assert_eq!(go(0x08, false), 3, "on its own, not the camera before");
            assert_eq!(go(0x08, true), 2, "on its own, the camera before");
        }
    }

    #[test]
    fn the_hook_is_the_bytes_it_replaced_on_this_build() {
        assert_eq!(TEST_EXPECT.len(), 18, "room for the 14-byte jump");
        assert_eq!(&TEST_EXPECT[..3], &[0x8A, 0x47, 0x34], "mov al, [rdi+34h]");
        for rule in [Rule::Idle, Rule::CrashOnly] {
            let s = stub(0x1234_5678, backs(0x1_4000_0000), rule);
            assert_eq!(
                &s[..3],
                &[0x51, 0x48, 0xB9],
                "what ours() reads the page from"
            );
            assert_eq!(&s[3..11], &0x1234_5678u64.to_le_bytes());
        }
        assert_ne!(
            stub(0x1234_5678, backs(0x1_4000_0000), Rule::Idle),
            stub(0x1234_5678, backs(0x1_4000_0000), Rule::CrashOnly),
            "told apart on a reload"
        );
    }

    /// The code older builds put in, as they made it: found again after an
    /// update, so it is driven and not taken for someone else's hook.
    #[test]
    fn the_older_builds_code_is_recognised() {
        let page = 0x1234_5678u64;
        let mut want = vec![0x51, 0x48, 0xB9];
        want.extend_from_slice(&page.to_le_bytes());
        want.extend_from_slice(&[0x80, 0xB9, 0x00, 0x08, 0x00, 0x00, 0x00, 0x74, 0x27]);
        want.extend_from_slice(&[0x48, 0x8B, 0x07, 0x48, 0x85, 0xC0, 0x74, 0x1F]);
        want.extend_from_slice(&[0x81, 0x38, 0xDB, 0xEA, 0xDA, 0x8E, 0x75, 0x17]);
        want.extend_from_slice(&[0xF6, 0x47, 0x34, 0x08, 0x74, 0x11]);
        want.extend_from_slice(&[0xF6, 0x86, 0xF6, 0x03, 0x00, 0x00, 0x04, 0x75, 0x08]);
        want.extend_from_slice(&[0xF0, 0x80, 0x67, 0x34, 0xF6, 0xF0, 0xFF, 0x01, 0x59]);
        let s = stub(page as usize, backs(0x1_4000_0000), Rule::CrashOnly);
        assert_eq!(&s[..want.len()], &want[..]);
    }
}
