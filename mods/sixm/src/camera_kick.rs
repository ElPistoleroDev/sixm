//! `camera.relative()` and `camera.set_relative(pitch, heading)`: the
//! gameplay camera's pitch and heading relative to the player's character,
//! read and turned by a script (a recoil kick, for one).
//!
//! The readers are named (`GET_GAMEPLAY_CAM_RELATIVE_PITCH`, `_HEADING`).
//! The setters aren't: the unnamed CAMERA natives where they would sit in the
//! table, just before `SET_GAMEPLAY_CAM_SHAKE_AMPLITUDE`, are
//! [`CANDIDATES`]. Until F9 `camprobe` has shown which turns the pitch and
//! which the heading and [`SET_PITCH`] / [`SET_HEADING`] are set to them,
//! `camera.set_relative` returns false with a reason and calls nothing.

use std::sync::{Mutex, PoisonError};

use larp_mod_api::{Args, Mod, natives as n};

pub const SET_PITCH: Option<u64> = None;
pub const SET_HEADING: Option<u64> = None;
pub const CANDIDATES: [u64; 3] = [0x71172154609F503F, 0x45F06CF45EEF51DA, 0xCE912BD152B1B563];

pub fn pitch(m: &Mod) -> Option<f32> {
    m.call(n::GET_GAMEPLAY_CAM_RELATIVE_PITCH, &Args::new()).map(|r| r.float()).filter(|v| v.is_finite())
}

pub fn heading(m: &Mod) -> Option<f32> {
    m.call(n::GET_GAMEPLAY_CAM_RELATIVE_HEADING, &Args::new()).map(|r| r.float()).filter(|v| v.is_finite())
}

/// Turns the camera; `Err` while the setters aren't confirmed.
pub fn set(m: &Mod, pitch: Option<f32>, heading: Option<f32>) -> Result<bool, &'static str> {
    let (Some(set_pitch), Some(set_heading)) = (SET_PITCH, SET_HEADING) else {
        return Err("not confirmed in this build yet");
    };
    if crate::story::active(m) {
        return Ok(false);
    }
    let mut done = true;
    if let Some(p) = pitch {
        done &= m.call(set_pitch, &Args::new().float(p).float(1.0)).is_some();
    }
    if let Some(h) = heading {
        done &= m.call(set_heading, &Args::new().float(h).float(1.0)).is_some();
    }
    Ok(done)
}

static LAST: Mutex<Option<String>> = Mutex::new(None);

/// F9's `camprobe [status]`: calls each candidate with the camera's pitch or
/// heading plus 10 degrees and reads both back at once.
pub fn command(m: &Mod, args: &[&str]) -> Result<String, String> {
    if args.first() == Some(&"status") {
        return Ok(LAST.lock().unwrap_or_else(PoisonError::into_inner).clone().unwrap_or_else(|| "camprobe: not run yet".into()));
    }
    if crate::story::active(m) {
        return Err("camprobe: not in story mode".into());
    }
    let mut lines = Vec::new();
    for hash in CANDIDATES {
        let (Some(p0), Some(h0)) = (pitch(m), heading(m)) else {
            return Err("camprobe: the camera can't be read here".into());
        };
        let called = m.call(hash, &Args::new().float(h0 + 10.0).float(1.0)).is_some();
        let (p1, h1) = (pitch(m).unwrap_or(p0), heading(m).unwrap_or(h0));
        lines.push(format!("{hash:016X}: {} pitch {p0:.1}->{p1:.1} heading {h0:.1}->{h1:.1}", if called { "called" } else { "refused" }));
    }
    let text = format!("camprobe: {}", lines.join("; "));
    m.log(&text);
    *LAST.lock().unwrap_or_else(PoisonError::into_inner) = Some(text.clone());
    Ok(text)
}
