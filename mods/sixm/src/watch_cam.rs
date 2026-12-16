//! `camera.watch(id)`: the view follows another player, as a server's
//! spectate command needs, until the resource lets go (`camera.watch()`), or
//! stops.
//!
//! It is a script camera of the killer camera's kind ([`crate::killer_cam`]),
//! made, moved and handed back the same way, with the same framing from
//! further off. The sky camera wins: while a teleport has it up, this camera
//! is handed back and made again once the sky camera is done. While the
//! watched player's character is missing here (it isn't made yet, or went for
//! a moment), the shot holds where it was. The game builds the world around
//! our own character, not around the camera: a resource that watches a
//! player far away moves its player near them too.

use std::f32::consts::PI;
use std::sync::{Mutex, MutexGuard, PoisonError};

use larp_mod_api::{Mod, script::camera};

use crate::script_markers::joaat;
use crate::sky_cam::{apply, with_ready};

/// How many times the killer camera's distance the camera keeps: about five
/// metres behind and a little above, the whole body in the picture.
const SCALE: f32 = 2.5;
/// Degrees.
const FOV: f32 = 50.0;

struct Watch {
    owner: String,
    player: u32,
    /// The camera while it shows them.
    cam: Option<i32>,
    /// The heading the camera looks from, kept from the first shot.
    side: Option<f32>,
}

static WATCH: Mutex<Option<Watch>> = Mutex::new(None);

fn watch() -> MutexGuard<'static, Option<Watch>> {
    WATCH.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The player watched now, if any.
pub fn watched() -> Option<u32> {
    watch().as_ref().map(|w| w.player)
}

/// `owner` asks to watch `player`, or (None) lets go. Another resource's
/// watch is replaced; letting go of one it doesn't own does nothing.
pub fn ask(m: &Mod, owner: &str, player: Option<u32>) {
    match player {
        Some(player) => {
            let mut w = watch();
            match w.as_mut() {
                Some(w) => {
                    if w.player != player {
                        w.side = None;
                    }
                    w.owner = owner.to_owned();
                    w.player = player;
                }
                None => *w = Some(Watch { owner: owner.to_owned(), player, cam: None, side: None }),
            }
        }
        None => {
            if watch().as_ref().is_some_and(|w| w.owner == owner) {
                stop(m);
            }
        }
    }
}

/// What `owner` asked for goes (it stopped, or its start failed). The camera
/// is handed back at the next tick.
pub fn release(owner: &str) {
    let mut w = watch();
    if w.as_ref().is_some_and(|w| w.owner == owner) {
        if let Some(cam) = w.as_ref().and_then(|w| w.cam) {
            *ENDED.lock().unwrap_or_else(PoisonError::into_inner) = Some(cam);
        }
        *w = None;
    }
}

/// A camera whose watch was let go of outside a tick: handed back at the
/// next one.
static ENDED: Mutex<Option<i32>> = Mutex::new(None);

fn hand_back(m: &Mod, cam: i32) {
    with_ready(|| {
        let _ = camera::render_script_cams(m, false, false, 0, true, false, 0);
        let _ = camera::destroy_cam(m, cam, false);
    });
}

/// Back to the game's camera at once and the watch gone; for sixm unloading
/// too.
pub fn stop(m: &Mod) {
    let w = watch().take();
    if let Some(cam) = w.and_then(|w| w.cam) {
        hand_back(m, cam);
    }
    if let Some(cam) = ENDED.lock().unwrap_or_else(PoisonError::into_inner).take() {
        hand_back(m, cam);
    }
}

pub fn tick(m: &Mod) {
    if let Some(cam) = ENDED.lock().unwrap_or_else(PoisonError::into_inner).take() {
        hand_back(m, cam);
    }
    let mut guard = watch();
    let Some(w) = guard.as_mut() else { return };
    // Not now: the camera is handed back and the watch kept.
    let paused = crate::sky_cam::busy()
        || crate::story::active(m)
        || !crate::net::joined()
        || !crate::sky_cam::ready_known();
    if paused {
        if let Some(cam) = w.cam.take() {
            hand_back(m, cam);
        }
        return;
    }
    let Some(plate) = crate::killer_cam::plate_of(m, w.player) else {
        // Held where it was until their character is here.
        return;
    };
    let cam = match w.cam {
        Some(cam) => cam,
        None => {
            let made = with_ready(|| camera::create_camera(m, joaat("DEFAULT_SCRIPTED_CAMERA") as i32, true))
                .flatten()
                .unwrap_or(-1);
            if made == -1 || made == 0 {
                return;
            }
            if w.side.is_none() {
                // From where the view is now, so the view turns as little as it can.
                let side = crate::sky_cam::view(m)
                    .map(|v| crate::killer_cam::side(plate, v.pos, v.heading + PI))
                    .unwrap_or(0.0);
                w.side = Some(side);
            }
            with_ready(|| {
                let _ = camera::set_cam_fov(m, made, FOV);
                let _ = camera::set_cam_active(m, made, true);
            });
            apply(m, made, crate::killer_cam::framing_far(plate, w.side.unwrap_or(0.0), SCALE));
            // No ease: the shot is where it should be at once.
            with_ready(|| camera::render_script_cams(m, true, false, 0, true, false, 0));
            w.cam = Some(made);
            m.log(&format!("watch camera: on #{}", w.player));
            return;
        }
    };
    apply(m, cam, crate::killer_cam::framing_far(plate, w.side.unwrap_or(0.0), SCALE));
}
