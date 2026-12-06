//! A stand-in for the indirect light the title traces rays for.
//!
//! With the ray-tracing structure builder off (`crate::pipeline::builder_runs`)
//! the title's rays find nothing. Its program that resolves the diffuse light
//! of its screen probes (`CS_ScreenProbes_TemporalResolve_*`) then leaves the
//! sky's light outdoors, nothing indoors (walls are black where no lamp or
//! sun reaches) and, in blocks of the picture's tiles, what the probes'
//! memory held. Right after that program the light is raised to an estimate
//! and bounded by a multiple of it.
//!
//! That a stand-in can be put there, and in which of the program's images,
//! is beloooo's find (VIctory-Belobug-AMD, 06031237, 4f45ab88, cd9f78ce,
//! GPL-3.0-or-later), which puts a constant there, shaded in creases from the
//! scene's depth. The estimate here is worked out from the frame instead, so
//! it follows the hour, the room and its lamps by itself: the light the
//! visible surfaces send out (the title keeps it for its own screen traces:
//! `CS_CacheScreenSpaceRadiance`, the frame before) is averaged in 64x36
//! cells, and every point gets the mean of the cells weighted by the share of
//! its surroundings they cover, as a directional value (first-order harmonics
//! at 160x90 points, taken between them by depth).
//!
//! What it assumes: what is not on screen sends out what is (with a slow
//! mean of the last seconds, so that turning into a dark corner is not black
//! at once). No occlusion but the creases'.
//!
//! `VICTORY_AMBIENT`:
//! - unset or `0`/`off`: the title's own output.
//! - a number: that share of the estimate (1: all of it).
//! - `constant:<level>`: the constant, as beloooo's fork has it.
//!
//! `VICTORY_AMBIENT_SHADE=<strength>,<radius in metres>` sets the creases.
//!
//! `VICTORY_AMBIENT_MEMORY=<share>[,<seconds>]` keeps the light seen by the
//! direction it came from: 16x16 directions around the camera (octahedral),
//! by the camera's own frame, which the title's view constants give (ReVIctory
//! found and decoded them: the resolve's 288-byte constants, (1, 0) of its
//! table). The light around and the estimate's level come from all
//! directions as seen in the last seconds, not from the screen alone, so
//! looking up, down or at a window does not swing the whole room. A
//! direction counts by how lately it was seen (none that never was), so a
//! bright first frame does not stay.
//!
//! Two rules from ReVIctory (zeex64, ReTerryDavis/ReVIctory 8236863b and
//! de114c98, GPL-3.0-or-later), each behind its switch:
//! - `VICTORY_AMBIENT_TITLE=1`: the title's own light decides. Each frame
//!   its resolve's output is tallied at the 160x90 points (four places
//!   each, not the sky, not the garbage) and its median taken: its typical
//!   light, about 0 indoors (it leaves black) and the sky's light out of
//!   doors whichever way the camera looks. What it left counts up to `most`
//!   times the estimate or its typical light, whichever is more, and it is
//!   raised only by the share of the estimate its typical light does not
//!   give, and where a pixel is far below it. Looking down at the road (dark
//!   asphalt on screen) no longer darkens what the title lit. The air and
//!   the reflections' bounds are never below theirs times it either.
//! - `VICTORY_AMBIENT_CALM=1`: bright regions light their surroundings, not
//!   the whole view. No cell counts for more than the tenth brightest of
//!   the cells or four times the middle one, whichever is more; what it has
//!   above that lights only points near it. And rises are slow: the slow
//!   mean follows rises four times slower than falls, and while the cells
//!   are brighter than it they are scaled down to it, so a window or a lit
//!   sign coming into view does not raise the whole room at once.
//!
//! The air of a room is lit by the same probes: without rays they hold the
//! sky's light indoors too, a brown veil at sunset. `VICTORY_AMBIENT_AIR`
//! bounds what the air scatters by a multiple of the light around.
//!
//! Transparent surfaces and particles take their light from a volume the
//! title's rays fill (`CS_SpatialFilterAlpha`, 32x16x64): without them it
//! holds the sky's light everywhere, and the dust and smoke of a room show
//! as white specks and a pale veil. `VICTORY_AMBIENT_ALPHA` bounds that
//! volume as the air's, right after the program that writes it.

use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::s;

use crate::host::{HostList, host};

/// Programs of the title the stand-in follows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Role {
    /// Resolves the diffuse light.
    Resolve,
    /// Keeps the light visible surfaces send out.
    Radiance,
    /// Adds the lamps' light to what the air scatters (the last program
    /// that writes that volume before it is summed up along the view).
    Air,
    /// Filters the light transparent surfaces and particles get, a volume
    /// before the eye (`CS_SpatialFilterAlpha`, the last program that writes
    /// it; `VICTORY_AMBIENT_ALPHA`).
    Alpha,
    Miss,
    ScreenHits,
    /// Clamps opaque temporal reflection history (`CS_UpdateHistory`).
    Reflected,
    /// Clamps see-through/glass sky-probe reflections (`CS_DeferredFallbacksAlpha_SkyProbe`).
    ReflectedAlpha,
    /// Clamps named reflection resolves (`VICTORY_AMBIENT_REFLECT_IN`, e.g.
    /// `CS_TemporalResolve2_Opaque,CS_TemporalResolve1_Alpha` for indoor glasses/eyes).
    ReflectedIn,
}

fn reflect_in() -> &'static [String] {
    static SET: OnceLock<Vec<String>> = OnceLock::new();
    SET.get_or_init(|| {
        let text = std::env::var("VICTORY_AMBIENT_REFLECT_IN")
            .unwrap_or_else(|_| "CS_TemporalResolve2_Opaque,CS_TemporalResolve1_Alpha".into());
        let names: Vec<String> = text
            .split(',')
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_owned)
            .collect();
        if !names.is_empty() && reflect_cap() > 0.0 && set() != Set::Off {
            tracing::info!(
                cap = reflect_cap(),
                count = names.len(),
                "named reflection resolves clamped (VICTORY_AMBIENT_REFLECT_IN)"
            );
        }
        names
    })
}

fn blue_filter() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_AMBIENT_BLUE_FILTER").is_none_or(|v| v != "0"))
}

/// The program's part in this, by its name in the container.
pub(crate) fn role(container: &[u8]) -> Option<Role> {
    let has = |name: &[u8]| container.windows(name.len()).any(|w| w == name);
    let variant = |name: &[u8]| {
        container.windows(name.len() + 9).any(|w| {
            w.starts_with(name)
                && w[name.len()..name.len() + 8]
                    .iter()
                    .all(u8::is_ascii_hexdigit)
                && w[name.len() + 8] == b'_'
        })
    };
    if variant(b"CS_RayMiss_") {
        Some(Role::Miss)
    } else if variant(b"CS_ResolveScreenSpace_") {
        Some(Role::ScreenHits)
    } else if has(b"CS_ScreenProbes_TemporalResolve") {
        Some(Role::Resolve)
    } else if has(b"CS_CacheScreenSpaceRadiance") {
        Some(Role::Radiance)
    } else if has(b"CS_AccumulateLocalLightInscatteringVolume") {
        Some(Role::Air)
    } else if alpha() > 0.0 && has(b"CS_SpatialFilterAlpha") {
        Some(Role::Alpha)
    } else if has(b"CS_DeferredFallbacksAlpha_SkyProbe") {
        Some(Role::ReflectedAlpha)
    } else if has(b"CS_UpdateHistory") {
        Some(Role::Reflected)
    } else if reflect_in().iter().any(|name| has(name.as_bytes())) {
        Some(Role::ReflectedIn)
    } else {
        None
    }
}

/// Where the resolve writes the diffuse light (R9G9B9E5 as 32-bit integers)
/// and reads the scene's depth, and where the other writes the light of
/// visible surfaces: root parameter and place in its table, in dwords.
pub(crate) const LIGHT: (u8, u32) = (1, 176);
/// The scene's depth: (0, 688), a view of format 21 (`R32_FLOAT_X8X24_TYPELESS`,
/// the depth plane). (0, 464) of the same table, read as the depth until
/// 2026-12-05, is the stencil plane of the same texture (format 22,
/// `X32_TYPELESS_G8X24_UINT`; ReVIctory found it, run x4n 1205-200858 logged
/// both): the stand-in placed every point by stencil bits.
pub(crate) const DEPTH: (u8, u32) = (0, 688);
/// The view formats the resolve's depth may have: the depth plane of a
/// depth-stencil texture, or a plain 32-bit float.
pub(crate) const DEPTH_FORMATS: [u32; 2] = [21, 41];
pub(crate) const RADIANCE: (u8, u32) = (1, 16);
/// Where the light the air scatters is.
pub(crate) const AIR: (u8, u32) = (1, 32);
/// Where `CS_SpatialFilterAlpha` writes the light of transparent surfaces and
/// particles (a volume of R11G11B10).
pub(crate) const ALPHA: (u8, u32) = (1, 24);
pub(crate) const MISS_LIGHT: (u8, u32) = (1, 104);
pub(crate) const HIT_LIGHT: (u8, u32) = (1, 128);
pub(crate) const HIT_DEPTH: (u8, u32) = (0, 448);
pub(crate) const REFLECTIONS: (u8, u32) = (1, 40);
pub(crate) const REFLECTIONS_ALPHA: (u8, u32) = (1, 48);
/// Candidate UAV slots for `VICTORY_AMBIENT_REFLECT_IN` programs
/// (`CS_TemporalResolve2_Opaque` at `(1, 128)`, `CS_TemporalResolve1_Alpha` at `(1, 136)`).
pub(crate) const REFLECTIONS_IN: [(u8, u32); 4] = [(1, 128), (1, 136), (1, 40), (1, 48)];

#[derive(Clone, Copy, PartialEq, Debug)]
enum Set {
    Off,
    Estimate(f32),
    Constant(f32),
}

fn parse(set: &str) -> Set {
    let set = set.trim();
    let number = |t: &str| {
        t.trim()
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite() && *v > 0.0)
    };
    match set.strip_prefix("constant:") {
        Some(level) => number(level).map_or(Set::Off, Set::Constant),
        None => number(set).map_or(Set::Off, Set::Estimate),
    }
}

fn set() -> Set {
    static SET: OnceLock<Set> = OnceLock::new();
    *SET.get_or_init(|| {
        match parse(&std::env::var("VICTORY_AMBIENT").unwrap_or_else(|_| "0.8".into())) {
            // With the band asked for and no share, the band's level.
            Set::Off => rt_band().map_or(Set::Off, |b| Set::Estimate(b.level)),
            set => set,
        }
    })
}

/// With ray tracing (`VICTORY_AMBIENT_RT=<least>,<most>[,<level>]`; unset:
/// off, the title's own light whenever the builder runs): the diffuse light
/// the title's resolve leaves is kept between `least` and `most` times the
/// estimate (level: the share of the estimate when `VICTORY_AMBIENT` is not
/// set, 0.8). The title's traced light flickers and goes black indoors while
/// the structures its rays walk are partly wrong (reports/RT-FLICKER.md): its
/// detail stays inside the band, its swings and black rooms do not.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Band {
    least: f32,
    most: f32,
    level: f32,
}

pub(crate) fn rt_band() -> Option<Band> {
    static SET: OnceLock<Option<Band>> = OnceLock::new();
    *SET.get_or_init(|| {
        let asked = std::env::var("VICTORY_AMBIENT_RT").ok().or_else(|| {
            std::env::var_os("VICTORY_BVH_BUILDER")
                .is_some_and(|v| v == "1")
                .then(|| "0.7,1.5".to_owned())
        });
        let band = parse_band(&asked?)?;
        tracing::info!(
            least = band.least,
            most = band.most,
            level = band.level,
            "the stand-in keeps the traced indirect light in a band (VICTORY_AMBIENT_RT)"
        );
        Some(band)
    })
}

fn parse_band(set: &str) -> Option<Band> {
    if set.trim() == "0" {
        return None;
    }
    let mut parts = set.split(',').map(|p| {
        p.trim()
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite() && *v >= 0.0)
    });
    let least = parts.next().flatten()?;
    let most = parts.next().flatten().unwrap_or(4.0).max(least).max(1e-3);
    let level = parts.next().flatten().filter(|v| *v > 0.0).unwrap_or(0.8);
    Some(Band { least, most, level })
}

/// Whether the stand-in is on: set, and the title's rays find nothing (or
/// the band is asked for with them).
pub(crate) fn on() -> bool {
    set() != Set::Off && (rt_band().is_some() || !crate::pipeline::builder_runs())
}

/// The title's leftover light is kept between these multiples of the
/// estimate: with rays, the band's; without, at least the estimate and at
/// most `VICTORY_AMBIENT_MOST` (default 8) times it. At 2.2 (the default
/// until 2026-12-05) shade by day was nearly black where the shade filled
/// the screen (the estimate is what the screen shows): a porch wall 6 of 255
/// beside sunlit ground at 206; the darkest quarter of a frame 9.3 at 2.2,
/// 11.8 at 4, 15.8 at 8 and 18.5 with ray tracing (VIctory-xmem issue 141,
/// two players' measurements). The title's exposure then rose for the black
/// shade and the sun, the sky and every reflection glared.
fn bounds() -> (f32, f32) {
    static MOST: OnceLock<f32> = OnceLock::new();
    match rt_band() {
        Some(b) if crate::pipeline::builder_runs() => (b.least, b.most),
        _ => {
            let most = *MOST.get_or_init(|| {
                std::env::var("VICTORY_AMBIENT_MOST")
                    .ok()
                    .and_then(|v| v.trim().parse::<f32>().ok())
                    .filter(|v| v.is_finite() && *v >= 1.0)
                    .unwrap_or(8.0)
            });
            (1.0, most)
        }
    }
}

/// The most the air scatters, as a multiple of the light around
/// (`VICTORY_AMBIENT_AIR=<multiple>`; unset or 0: what the title has).
fn air() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| {
        let set = std::env::var("VICTORY_AMBIENT_AIR").unwrap_or_else(|_| "1.5".into());
        set.trim()
            .parse()
            .ok()
            .filter(|v: &f32| v.is_finite() && *v > 0.0)
            .unwrap_or(0.0)
    })
}

/// The most light transparent surfaces and particles get from their volume,
/// as a multiple of the light around (`VICTORY_AMBIENT_ALPHA=<multiple>`;
/// unset: 1, on; 0: what the title has; [`Role::Alpha`]).
///
/// The title keeps that light in a volume before the eye (32x16 cells, 64
/// deep) from rays of its own (`CS_GatherAlphaVBuffer`, `CS_ShadeAlpha`, then
/// a variance and a spatial filter). Without the structures its rays find the
/// sky from everywhere, and the dust and smoke in a room's air are lit as
/// under the open sky: white specks and a pale veil over the picture (the
/// bar interiors, RX 6800 XT, Series X; gone with the bound at 1 and at 4).
/// Under the sky the light around is of the sky's order and the bound changes
/// nothing seen.
fn alpha() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| {
        let set = std::env::var("VICTORY_AMBIENT_ALPHA").unwrap_or_else(|_| "1".into());
        alpha_from(&set)
    })
}

/// [`alpha`] from its setting: a finite multiple over 0, else 0 (off).
fn alpha_from(set: &str) -> f32 {
    set.trim()
        .parse()
        .ok()
        .filter(|v: &f32| v.is_finite() && *v > 0.0)
        .unwrap_or(0.0)
}

fn reflect_cap() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| {
        let set = std::env::var("VICTORY_AMBIENT_REFLECT").unwrap_or_else(|_| "1".into());
        set.trim()
            .parse()
            .ok()
            .filter(|v: &f32| v.is_finite() && *v > 0.0)
            .unwrap_or(0.0)
    })
}

fn reflect_see_through() -> bool {
    static SET: OnceLock<bool> = OnceLock::new();
    *SET.get_or_init(|| std::env::var_os("VICTORY_REFLECT_SEE_THROUGH").is_none_or(|v| v != "0"))
}

pub(crate) fn specular() -> Option<(f32, f32)> {
    static SET: OnceLock<Option<(f32, f32)>> = OnceLock::new();
    if crate::pipeline::builder_runs() {
        return None;
    }
    *SET.get_or_init(|| {
        let value = std::env::var("VICTORY_AMBIENT_SPECULAR").unwrap_or_else(|_| "0.8,0.0".into());
        let mut parts = value
            .split(',')
            .map(|v| v.trim().parse::<f32>().ok().filter(|v| v.is_finite()));
        Some((
            parts.next().flatten().filter(|v| *v > 0.0)?,
            parts.next().flatten().unwrap_or(0.0).clamp(0.0, 1.0),
        ))
    })
}

/// How the slow mean of the light around follows the frames
/// (`VICTORY_AMBIENT_SETTLE=<time constant in ms>[,<jump factor>[,<fresh
/// seconds>]]`; unset: 250,0; 0: 0.04 of the way a frame, as before, which is 25
/// frames: 0.8 s at the console's 30 frames a second, 2-4 s at 7-13). Set,
/// it is the same share of the way a second whatever the frame rate, and a
/// change by more than the jump factor (default 0: none) is taken at
/// once, and the memory's directions not in view are forgotten.
/// No jumps by default since 2026-12-05: indoors, turning from a window to a
/// wall changed the light in view more than three times, and each jump made
/// the memory forget the window: the room was lit by the dark wall alone,
/// fell to black and the title's exposure climbed to its top, so the window
/// blinded when it came back. Light probe of the same walk in one room, 3
/// against 0: 12 jumps in 90 s against none, exposure above +1 a fifth of the
/// time against never, near-black frames 26 % against none, the stand-in's
/// median light 0.063 against 0.169 (runs 1205-202113 and the one after the
/// ONCE try). Directions in view follow in a quarter second either way; one
/// out of view fades over the memory's seconds. Fresh seconds (default 0: none): for that long after such a jump
/// the light the title's own resolve left is bounded by the estimate, not
/// four times it, rising back to four times by the end.
#[derive(Clone, Copy)]
struct Settle {
    ms: f32,
    jump: f32,
    fresh: f32,
}

fn settle() -> Option<Settle> {
    static SET: OnceLock<Option<Settle>> = OnceLock::new();
    *SET.get_or_init(|| {
        // Default on (250 ms; no jump, see above; reports/LIGHT-POPIN.md); `0`
        // gives the old 0.04 of the way a frame.
        let set = std::env::var("VICTORY_AMBIENT_SETTLE").unwrap_or_else(|_| "250,0".to_owned());
        let mut parts = set.split(',').map(|p| p.trim().parse::<f32>().ok());
        let ms = parts
            .next()
            .flatten()
            .filter(|v| v.is_finite() && *v > 0.0)?;
        let jump = parts
            .next()
            .flatten()
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(0.0);
        let fresh = parts
            .next()
            .flatten()
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(0.0);
        tracing::info!(
            ms,
            jump,
            fresh,
            "the stand-in's mean of the light around settles by the clock (VICTORY_AMBIENT_SETTLE)"
        );
        Some(Settle { ms, jump, fresh })
    })
}

/// The share of the way the slow mean goes at this frame's keeping
/// ([`Role::Radiance`]; the other passes do not read it).
fn follow(role: Role) -> f32 {
    match settle() {
        Some(settle) if role == Role::Radiance => 1.0 - (-frame_ms(role) / settle.ms).exp(),
        _ => 0.04,
    }
}

/// Milliseconds since the last keeping ([`Role::Radiance`], once a frame);
/// the first, and after a pause of over a second, as a frame of 30. Other
/// roles: the last answer.
fn frame_ms(role: Role) -> f32 {
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
    static LAST: AtomicU64 = AtomicU64::new(0);
    static DT: AtomicU32 = AtomicU32::new(0x4204_0000); // 33.0
    if role != Role::Radiance {
        return f32::from_bits(DT.load(Relaxed));
    }
    // (Asked twice in a keeping: the words and the share.)
    static ASKED: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::now_ms();
    if ASKED.swap(now, Relaxed) == now {
        return f32::from_bits(DT.load(Relaxed));
    }
    let last = LAST.swap(now, Relaxed);
    let dt = match now.saturating_sub(last) {
        0 => 1.0,
        dt if last == 0 || dt > 1000 => 33.0,
        dt => dt as f32,
    };
    DT.store(dt.to_bits(), Relaxed);
    dt
}

fn filter() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| {
        let set = std::env::var("VICTORY_AMBIENT_FILTER").unwrap_or_default();
        let v = set
            .trim()
            .parse()
            .ok()
            .filter(|v: &f32| v.is_finite() && *v >= 0.0)
            .unwrap_or(2.0);
        tracing::info!(
            filter = v,
            "probe colours taken as garbage (VICTORY_AMBIENT_FILTER)"
        );
        v
    })
}

/// The memory of the light by direction (module doc):
/// `VICTORY_AMBIENT_MEMORY=<share>[,<seconds>]`; unset, 0 or off: none.
/// Share: how much of the estimate is the memory's (1: all of it). Seconds
/// (default 20): how long a direction out of sight goes on counting.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Memory {
    share: f32,
    fade: f32,
}

fn parse_memory(set: &str) -> Option<Memory> {
    let mut parts = set.split(',').map(|p| p.trim().parse::<f32>().ok());
    let share = parts
        .next()
        .flatten()
        .filter(|v| v.is_finite() && *v > 0.0)?
        .min(1.0);
    let fade = parts
        .next()
        .flatten()
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(20.0);
    Some(Memory { share, fade })
}

fn memory() -> Option<Memory> {
    static SET: OnceLock<Option<Memory>> = OnceLock::new();
    *SET.get_or_init(|| {
        let memory = parse_memory(&std::env::var("VICTORY_AMBIENT_MEMORY").unwrap_or_default());
        if let Some(m) = memory {
            tracing::info!(
                share = m.share,
                fade = m.fade,
                "the stand-in remembers the light by direction, by the title's camera (VICTORY_AMBIENT_MEMORY)"
            );
        }
        memory
    })
}

/// The camera as the title's view constants give it: the world directions of
/// the view's right, up and away (orthonormal), and the tangents of half the
/// view across and up.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Camera {
    right: [f32; 3],
    up: [f32; 3],
    away: [f32; 3],
    tan: [f32; 2],
}

/// Where the title's 288-byte view constants are in its resolve's table
/// (ReVIctory's VIEW_RESOLVE).
pub(crate) const VIEW: (u8, u32) = (1, 0);

/// The camera from the first 60 bytes of the title's view constants, as
/// ReVIctory decodes them (`camera_frame_from_view`, ReTerryDavis/ReVIctory,
/// GPL-3.0-or-later): words 0 and 1 the tangents, 2 `-near * far / (far -
/// near)`, 13 and 14 near and far; the right, up and away directions are
/// words 4, 7, 10 over the first tangent, 5, 8, 11 over the second, and 6, 9,
/// 12. None if they do not look like a perspective view.
pub(crate) fn camera_from_view(bytes: &[u8]) -> Option<Camera> {
    let w = |i: usize| -> Option<f32> {
        Some(f32::from_le_bytes(
            bytes.get(i * 4..i * 4 + 4)?.try_into().ok()?,
        ))
    };
    let (tx, ty, pa, near, far) = (w(0)?, w(1)?, w(2)?, w(13)?, w(14)?);
    if ![tx, ty, pa, near, far].into_iter().all(f32::is_finite)
        || !(0.01..10.0).contains(&tx)
        || !(0.01..10.0).contains(&ty)
        || !(1e-4..100.0).contains(&near)
        || far <= near * 2.0
        || far >= 1e7
        || (pa - (-near * far / (far - near))).abs() > 0.01 * near
    {
        return None;
    }
    let norm = |v: [f32; 3]| -> Option<[f32; 3]> {
        let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
        (l.is_finite() && l > 1e-4).then(|| v.map(|c| c / l))
    };
    let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let away = norm([w(6)?, w(9)?, w(12)?])?;
    let right = norm([w(4)? / tx, w(7)? / tx, w(10)? / tx])?;
    let up = norm([w(5)? / ty, w(8)? / ty, w(11)? / ty])?;
    // Nearly at right angles, as a camera's are; then exactly so.
    if dot(away, right).abs() > 0.05 || dot(away, up).abs() > 0.05 || dot(right, up).abs() > 0.05 {
        return None;
    }
    let right = norm(std::array::from_fn(|i| {
        right[i] - dot(right, away) * away[i]
    }))?;
    let up = norm(std::array::from_fn(|i| {
        up[i] - dot(up, away) * away[i] - dot(up, right) * right[i]
    }))?;
    Some(Camera {
        right,
        up,
        away,
        tan: [tx, ty],
    })
}

/// The last camera the title's resolve was given, and when (ms).
static CAMERA: Mutex<Option<(Camera, u64)>> = Mutex::new(None);

/// At the resolve: its view constants' first bytes (the camera).
pub(crate) fn note_view(bytes: &[u8]) {
    let camera = camera_from_view(bytes);
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| tracing::info!(?camera, "the stand-in's memory: the title's camera"));
    if let Some(camera) = camera {
        *CAMERA.lock().unwrap_or_else(|e| e.into_inner()) = Some((camera, crate::host::now_ms()));
    }
}

/// The camera to remember by: none without the memory, or when the title's
/// was not read in the last half second.
fn camera() -> Option<Camera> {
    memory()?;
    let (camera, at) = (*CAMERA.lock().unwrap_or_else(|e| e.into_inner()))?;
    (crate::host::now_ms().saturating_sub(at) <= 500).then_some(camera)
}

/// Whether the resolve's view constants are wanted ([`note_view`]).
pub(crate) fn wants_view() -> bool {
    memory().is_some()
}

/// ReVIctory's rules (module doc): `VICTORY_AMBIENT_TITLE=1` (the title's
/// own light decides) and `VICTORY_AMBIENT_CALM=1` (bright regions light
/// their surroundings; rises slow). Off unless set to 1.
fn rule(name: &'static str, said: &'static str, cell: &'static OnceLock<bool>) -> bool {
    *cell.get_or_init(|| {
        let on = std::env::var(name).is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("{said} ({name})");
        }
        on
    })
}

fn anchor() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    rule(
        "VICTORY_AMBIENT_TITLE",
        "the stand-in takes the title's own typical light as a floor",
        &ON,
    )
}

fn calm() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    rule(
        "VICTORY_AMBIENT_CALM",
        "bright regions light only their surroundings; the light rises slowly",
        &ON,
    )
}

/// Strength and radius of the creases' shade.
fn shade() -> [f32; 2] {
    static SET: OnceLock<[f32; 2]> = OnceLock::new();
    *SET.get_or_init(|| {
        let mut shade = [1.0, 0.6];
        let set = std::env::var("VICTORY_AMBIENT_SHADE").unwrap_or_default();
        for (to, v) in shade.iter_mut().zip(set.split(',')) {
            if let Ok(v) = v.trim().parse() {
                *to = v;
            }
        }
        shade
    })
}

const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=33, b0), DescriptorTable(SRV(t0)), DescriptorTable(UAV(u0)), UAV(u1), UAV(u2), UAV(u3)"
#define CX 64
#define CY 36
#define CELLS (CX * CY)
#define PX 160
#define PY 90
// After the cells (CELLS: the light around; CELLS + 1 on: where they are):
// the memory's numbers, then its directions.
#define MEM (2 * CELLS + 1)
// The mean of the screen this frame.
#define NOW (MEM + 0)
// Three (red, green, blue): the memory's direction (view space) and mean.
#define HARM (MEM + 1)
// The memory's mean, and 1 + seconds since it jumped (0: nothing yet).
#define AROUND (MEM + 4)
// Directions seen this frame, of 256; jumps so far.
#define TALLIED (MEM + 5)
// 16x16 directions: their light, and 1 + seconds since seen (0: never).
#define BINS (MEM + 16)
cbuffer Set : register(b0) {
    float level; float constant; float strength; float radius;
    float near; float tan_y; uint width; uint height;
    float follow; float most; float air; uint probe;
    float jump; float fresh; float dt; float least;
    float filter; uint anchor; uint calm;
    // The memory (`memory` > 0): its share, how long a direction counts
    // after it was seen, and the camera's frame (world directions of the
    // view's x right, y up, z away; the tangents of half the view).
    float memory; float fade;
    float rx; float ry; float rz; float ux; float uy; float uz; float fx; float fy; float fz;
    float cam_tx; float cam_ty; uint cam_ok;
};
Texture2D<float> depth : register(t0);
// Cells: the light they send out (then, at CELLS, the slow mean), from
// CELLS + 1 on where they are.
RWStructuredBuffer<float4> cells : register(u1);
// Three a point: red, green and blue, each a mean and a direction.
RWStructuredBuffer<float4> points : register(u2);
// For the light probe (`crate::lightprobe`): sampled pixels, and the sums of
// what the title's resolve left, what was found and what was written.
RWByteAddressBuffer stats : register(u3);
static const float3 LUMA = float3(0.2126, 0.7152, 0.0722);
// Where in `stats` (past the light probe's 16 bytes) the title's own light
// is tallied, in how many octaves, where its median is, and where the scale
// of the cells as they are now to the slow mean is (ReVIctory).
#define TALLY 64
#define OCTAVES 32
#define TITLE_AT 192
#define SCALE_AT 200

// The title's own light this frame (`anchor`): the median of what its
// resolve left on the surfaces seen; 0 without the switch.
float title_light() {
    return anchor != 0 ? asfloat(stats.Load(TITLE_AT)) : 0.0;
}

// The octave of a brightness among OCTAVES (0: black, below 2^-16).
uint octave(float l) {
    return l < exp2(-16.0) ? 0 : uint(clamp(floor(log2(l)) + 17.0, 1.0, OCTAVES - 1.0));
}

// The brightness below which that share of what was tallied by octaves
// is, within the octave by the share below it (the lowest is black).
float quantile(uint bins[OCTAVES], float share) {
    uint all = 0;
    for (uint i = 0; i < OCTAVES; i++) all += bins[i];
    float middle = float(all) * share, before = 0.0;
    for (uint j = 0; j < OCTAVES; j++) {
        float n = float(bins[j]);
        if (n > 0.0 && before + n >= middle) {
            return j == 0 ? 0.0 : exp2(float(j) - 17.0 + saturate((middle - before) / n));
        }
        before += n;
    }
    return 0.0;
}

// A direction (not of unit length) from a place on the octahedral map.
float3 octa(float2 e) {
    float3 v = float3(e, 1.0 - abs(e.x) - abs(e.y));
    if (v.z < 0.0) v.xy = (1.0 - abs(v.yx)) * float2(v.x >= 0.0 ? 1.0 : -1.0, v.y >= 0.0 ? 1.0 : -1.0);
    return v;
}

// From the view to the world, as the title's view constants give it: rows
// of the matrix whose columns are the view's right, up and away.
float3x3 turn() {
    return float3x3(rx, ux, fx, ry, uy, fy, rz, uz, fz);
}

// Where a view direction lands among the cells; false off screen.
bool to_cell(float3 d, out float2 c) {
    c = 0.0;
    if (d.z <= 0.05) return false;
    c = float2((d.x / d.z / cam_tx + 1.0) * 0.5 * CX - 0.5, (1.0 - d.y / d.z / cam_ty) * 0.5 * CY - 0.5);
    return all(c >= -0.5) && all(c <= float2(CX, CY) - 0.5);
}

// With the memory (`memory` > 0, once it holds something): the light from
// all directions around as they were last seen, on a surface facing `n`
// (view space), times how much brighter than the screen's mean the screen
// is around this point. Without: `found` as it is.
float3 remembered(float3 found, float3 all, float3 n) {
    if (memory <= 0.0 || cells[AROUND].a < 1.0) return found;
    float4 r = cells[HARM], g = cells[HARM + 1], b = cells[HARM + 2];
    float3 m = float3(r.w, g.w, b.w);
    float3 lit = m + 2.0 * float3(dot(r.xyz, n), dot(g.xyz, n), dot(b.xyz, n));
    lit = clamp(lit, 0.1 * m, 3.0 * m);
    float here = clamp(dot(all, LUMA) / max(dot(cells[NOW].rgb, LUMA), 1e-5), 0.25, 4.0);
    return lerp(found, lit * here, memory);
}

// The point seen at a texel, in metres from the eye (x right, y up, z away).
float3 seen(int2 p, float2 size) {
    float d = depth.Load(int3(clamp(p, int2(0, 0), int2(size) - 1), 0));
    float z = min(near / max(d, 1e-7), 1000.0);
    float2 ndc = (float2(p) + 0.5) / size * 2.0 - 1.0;
    return float3(ndc.x * tan_y * size.x / size.y * z, -ndc.y * tan_y * z, z);
}

#ifdef KEEP
RWTexture2D<float3> radiance : register(u0);
[RootSignature(RS)]
[numthreads(8, 4, 1)]
void keep(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    radiance.GetDimensions(w, h);
    float3 sum = 0;
    for (uint y = 0; y < 5; y++) for (uint x = 0; x < 5; x++) {
        uint2 p = uint2((float2(at.xy) + (float2(x, y) + 0.5) / 5.0) * float2(w, h) / float2(CX, CY));
        float3 c = max(radiance[p], 0.0);
        c = any(isnan(c)) || any(isinf(c)) ? 0.0 : c;
        // Lamps and glints count, but not for everything.
        sum += c / max(1.0, dot(c, LUMA) / 20.0);
    }
    cells[at.y * CX + at.x] = float4(sum / 25.0, 1.0);
}
[RootSignature(RS)]
[numthreads(1, 1, 1)]
void mean() {
    // (`calm`) A few bright cells (a lit window, a sign, a lamp coming into
    // view) do not lift the light everywhere: no cell counts for more than
    // the tenth brightest of them or four times the middle one, whichever
    // is more; what it has above that it keeps for its surroundings alone
    // (`gather`), as the share above it in its fourth part.
    uint bins[OCTAVES];
    for (uint o = 0; o < OCTAVES; o++) bins[o] = 0;
    if (calm != 0) {
        for (uint i = 0; i < CELLS; i++) bins[octave(dot(cells[i].rgb, LUMA))] += 1;
    }
    float cap = calm != 0 ? max(max(quantile(bins, 0.9), 4.0 * quantile(bins, 0.5)), 1e-6) : 3.4e38;
    float3 sum = 0;
    for (uint j = 0; j < CELLS; j++) {
        float3 c = cells[j].rgb;
        float l = dot(c, LUMA);
        float k = l > cap ? cap / l : 1.0;
        cells[j] = float4(c * k, 1.0 / k);
        sum += c * k;
    }
    float4 was = cells[CELLS];
    float3 now = sum / CELLS;
    // (`jump` > 0: a change of more than that factor either way is
    // followed at once, as a new room is.)
    float a = max(dot(now, LUMA), 1e-5), b = max(dot(was.rgb, LUMA), 1e-5);
    bool jumped = jump > 0.0 && max(a / b, b / a) > jump;
    // (`calm`) Rises are followed four times slower than falls: lights
    // coming into view do not pump the scene.
    float share = calm != 0 && a > b ? 1.0 - pow(1.0 - follow, 0.25) : follow;
    // Its fourth part: seconds since the light around last jumped (from
    // 0.001; 0: nothing kept yet).
    float age = was.a > 0.0 && !jumped ? was.a + dt : 0.001;
    float3 slow = was.a > 0.0 ? lerp(was.rgb, now, jumped ? 1.0 : share) : now;
    cells[CELLS] = float4(slow, age);
    // The cells as they are now, brighter than the slow mean, are scaled
    // down to it (`gather`): the light rises as the slow mean does, and
    // falls at once.
    stats.Store(SCALE_AT, asuint(calm != 0 ? min(1.0, max(dot(slow, LUMA), 1e-9) / a) : 1.0));
    cells[NOW] = float4(now, 1.0);
}

// The memory of the light by direction (`memory`), once a frame after
// `mean`, with the camera's frame: one thread a direction.
groupshared float4 ga[256];
groupshared float4 gb[256];
groupshared float4 gc[256];
groupshared float4 gd[256];
void reduce(uint t) {
    GroupMemoryBarrierWithGroupSync();
    for (uint s = 128; s > 0; s >>= 1) {
        if (t < s) {
            ga[t] += ga[t + s];
            gb[t] += gb[t + s];
            gc[t] += gc[t + s];
            gd[t] += gd[t + s];
        }
        GroupMemoryBarrierWithGroupSync();
    }
}
// The cells between the four around a place in cell units.
float3 between(float2 c) {
    c = clamp(c, float2(0.0, 0.0), float2(CX - 1, CY - 1));
    int2 a = int2(floor(c));
    int2 b = min(a + 1, int2(CX - 1, CY - 1));
    float2 f = c - float2(a);
    float3 p = cells[a.y * CX + a.x].rgb, q = cells[a.y * CX + b.x].rgb;
    float3 r = cells[b.y * CX + a.x].rgb, s = cells[b.y * CX + b.x].rgb;
    return lerp(lerp(p, q, f.x), lerp(r, s, f.x), f.y);
}
[RootSignature(RS)]
[numthreads(256, 1, 1)]
void remember(uint t : SV_GroupIndex) {
    float3x3 world = turn();
    float4 around = cells[AROUND];
    bool started = around.a >= 1.0;
    // 1. This direction: what of it is on screen now (nine places in it).
    float2 o = (float2(t % 16, t / 16) + 0.5) / 16.0 * 2.0 - 1.0;
    float3 dw = normalize(octa(o));
    float3 lit = 0;
    float on = 0;
    for (uint i = 0; i < 9; i++) {
        float2 at;
        float3 dv = mul(normalize(octa(o + (float2(i % 3, i / 3) - 1.0) * (2.0 / 48.0))), world);
        if (to_cell(dv, at)) {
            lit += between(at);
            on += 1.0;
        }
    }
    bool seen = on >= 5.0;
    lit = seen ? lit / on : 0.0;
    float4 bin = cells[BINS + t];
    bool kept = bin.a >= 1.0 && bin.a < 1.0 + fade;
    ga[t] = seen ? float4(lit, 1.0) : 0.0;
    gb[t] = seen && kept ? float4(dot(lit, LUMA), dot(bin.rgb, LUMA), 1.0, 0.0) : 0.0;
    gc[t] = 0;
    gd[t] = 0;
    reduce(t);
    float4 shown = ga[0];
    float3 pair = gb[0].xyz;
    GroupMemoryBarrierWithGroupSync();
    // A new place (the light of directions seen lately changed by more than
    // `jump` either way) or the first frame: those not seen now are
    // forgotten.
    float a = max(pair.x, 1e-5), b = max(pair.y, 1e-5);
    bool jumped = !started || (jump > 0.0 && pair.z >= 3.0 && max(a / b, b / a) > jump);
    if (seen) {
        bin = float4(bin.a >= 1.0 && !jumped ? lerp(bin.rgb, lit, follow) : lit, 1.0);
    } else if (jumped) {
        bin = 0.0;
    } else if (bin.a >= 1.0) {
        bin.a += dt;
    }
    cells[BINS + t] = bin;
    // 2. The mean over the directions and its direction (first-order
    // harmonics), each by the solid angle it covers and by how lately it was
    // seen: one never seen counts for nothing (a bright first frame does not
    // stay), one out of sight less and less over `fade` seconds.
    float3 p = octa(o);
    float lately = bin.a >= 1.0 ? exp(-(bin.a - 1.0) / max(fade, 0.1)) : 0.0;
    float wt = lately / pow(length(p), 3.0);
    ga[t] = float4(bin.rgb * wt, wt);
    gb[t] = float4(bin.r * wt * dw, 0.0);
    gc[t] = float4(bin.g * wt * dw, 0.0);
    gd[t] = float4(bin.b * wt * dw, 0.0);
    reduce(t);
    if (t == 0) {
        float whole = ga[0].w;
        float3 now = cells[NOW].rgb;
        float3 m = whole > 1e-6 ? ga[0].rgb / whole : now;
        whole = max(whole, 1e-6);
        // Into the view (the turn's inverse is its transpose).
        cells[HARM] = float4(mul(gb[0].xyz / whole, world), m.r);
        cells[HARM + 1] = float4(mul(gc[0].xyz / whole, world), m.g);
        cells[HARM + 2] = float4(mul(gd[0].xyz / whole, world), m.b);
        float age = jumped ? 0.001 : (started ? around.a - 1.0 : 0.0) + dt;
        cells[AROUND] = float4(m, 1.0 + age);
        cells[CELLS] = float4(m, age);
        float4 was = cells[TALLIED];
        cells[TALLIED] = float4(shown.w, was.y + (jumped && started ? 1.0 : 0.0), 0.0, 0.0);
    }
}
#endif

#ifdef PLACE
[RootSignature(RS)]
[numthreads(8, 4, 1)]
void place(uint3 at : SV_DispatchThreadID) {
    float2 size = float2(width, height);
    float3 p = seen(int2((float2(at.xy) + 0.5) * size / float2(CX, CY)), size);
    cells[CELLS + 1 + at.y * CX + at.x] = float4(p, p.z * p.z);
}
#endif

#ifdef GATHER
[RootSignature(RS)]
[numthreads(8, 2, 1)]
void gather(uint3 at : SV_DispatchThreadID) {
    float2 size = float2(width, height);
    float3 p = seen(int2((float2(at.xy) + 0.5) * size / float2(PX, PY)), size);
    float r2 = 0.25 + 0.0025 * p.z * p.z;
    float whole = 0;
    float3 toward = 0, light = 0, red = 0, green = 0, blue = 0;
    for (uint i = 0; i < CELLS; i++) {
        float4 c = cells[CELLS + 1 + i];
        float4 cell = cells[i];
        float3 d = c.xyz - p;
        float dd = dot(d, d);
        // What a bright cell has above the others' (`mean`, `calm`) lights
        // only what is near it (its fourth part is 1 without).
        float3 L = cell.rgb * (1.0 + max(cell.a - 1.0, 0.0) * r2 / (dd + r2));
        float w = c.w / (dd + r2);
        float3 dir = d / sqrt(dd + 0.25 * r2);
        whole += w;
        toward += w * dir;
        light += w * L;
        red += w * L.r * dir;
        green += w * L.g * dir;
        blue += w * L.b * dir;
    }
    // Scaled to the slow mean while the light rises (`calm`; 0: not yet
    // written).
    float scale = asfloat(stats.Load(SCALE_AT));
    scale = calm != 0 && scale > 0.0 && scale <= 1.0 ? scale : 1.0;
    whole = max(whole, 1e-6);
    toward /= whole;
    whole /= scale;
    light /= whole;
    uint at0 = (at.y * PX + at.x) * 3;
    points[at0] = float4(red / whole - light.r * toward, light.r);
    points[at0 + 1] = float4(green / whole - light.g * toward, light.g);
    points[at0 + 2] = float4(blue / whole - light.b * toward, light.b);
}
#endif

#ifdef AIR
RWTexture3D<float3> scattered : register(u0);
// No more than a multiple of the light around: of the room as the last
// seconds showed it, and of the surface seen in this direction (towards a
// window the air outside may be as bright as the sky is).
[RootSignature(RS)]
[numthreads(8, 8, 2)]
void clear_air(uint3 at : SV_DispatchThreadID) {
    uint w, h, d;
    scattered.GetDimensions(w, h, d);
    if (at.x >= w || at.y >= h || at.z >= d) return;
    uint2 q = min(uint2((float2(at.xy) + 0.5) / float2(w, h) * float2(PX, PY)), uint2(PX - 1, PY - 1));
    uint at0 = (q.y * PX + q.x) * 3;
    float3 seen_there = float3(points[at0].w, points[at0 + 1].w, points[at0 + 2].w);
    float far = float(at.z) / float(d);
    // (Nor less than a multiple of the title's own light, `anchor`: out of
    // doors the sky's, which the screen may not show.)
    float cap = air * max(lerp(dot(cells[CELLS].rgb, LUMA), dot(seen_there, LUMA), far), title_light());
    float3 c = scattered[at];
    float has = dot(c, LUMA);
    if (has > cap) scattered[at] = c * (cap / has);
}
#endif

#if defined(RAISE) || defined(HOLD) || defined(TITLE)
RWTexture2D<uint> light : register(u0);
float3 unpack(uint v) {
    return float3(v & 511, (v >> 9) & 511, (v >> 18) & 511) * exp2(float(v >> 27) - 24.0);
}
uint pack(float3 c) {
    c = clamp(c, 0.0, 65408.0);
    float top = max(c.r, max(c.g, c.b));
    int e = clamp(int(floor(log2(max(top, 1e-9)))) + 16, 0, 31);
    float scale = exp2(float(24 - e));
    if (top * scale >= 511.5) { e = min(e + 1, 31); scale = exp2(float(24 - e)); }
    uint3 m = min(uint3(c * scale + 0.5), 511u);
    return m.r | (m.g << 9) | (m.b << 18) | (uint(e) << 27);
}
#endif

bool is_garbage_probe(float3 c) {
    // Reject magenta, neon-green, and (when FILTER_BLUE=1) excess blue probe noise.
    if (filter <= 0.5) return false;
    if (c.g < 0.5 * min(c.r, c.b) && max(c.r, c.b) > 0.02) return true;
    if (c.g > 1.8 * max(c.r, c.b) && c.g > 0.05) return true;
#if FILTER_BLUE
    if (filter > 1.5 && c.b > 2.5 * c.g && c.b > c.r && c.b > 0.02) return true;
#endif
    return false;
}

#ifdef TITLE
// The title's own light (`anchor`): what its resolve left, tallied by
// octaves of brightness at four places around each of the 160x90 points
// (not the sky, not the garbage), in `stats` from TALLY; then its median at
// TITLE_AT, with how many places were tallied, and the tally cleared.
// (`light` as RAISE has it, above.)
[RootSignature(RS)]
[numthreads(8, 2, 1)]
void tally(uint3 at : SV_DispatchThreadID) {
    float2 size = float2(width, height);
    float2 cell = size / float2(PX, PY);
    for (uint k = 0; k < 4; k++) {
        int2 p = int2((float2(at.xy) + float2(k & 1, k >> 1) * 0.5 + 0.25) * cell);
        if (seen(p, size).z > 900.0) continue;
        float3 c = unpack(light[p]);
        if (any(isnan(c)) || any(isinf(c)) || is_garbage_probe(c)) continue;
        uint ignored;
        stats.InterlockedAdd(TALLY + 4 * octave(dot(c, LUMA)), 1, ignored);
    }
}
[RootSignature(RS)]
[numthreads(1, 1, 1)]
void typical() {
    uint bins[OCTAVES];
    uint all = 0;
    for (uint i = 0; i < OCTAVES; i++) {
        bins[i] = stats.Load(TALLY + 4 * i);
        all += bins[i];
    }
    // (Fewer than 64 places: the view is sky, or nothing is known.)
    float t = all >= 64 ? quantile(bins, 0.5) : 0.0;
    stats.Store2(TITLE_AT, uint2(asuint(t), all));
    for (uint k = 0; k < OCTAVES; k++) stats.Store(TALLY + 4 * k, 0);
}
#endif

#ifdef HOLD
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void hold(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    light.GetDimensions(w, h);
    if (at.x >= w || at.y >= h) return;
    float cap = max(air * max(dot(cells[CELLS].rgb, LUMA), title_light()), 1e-6);
    float3 c = unpack(light[at.xy]);
    c = (any(isnan(c)) || any(isinf(c))) ? 0.0 : max(c, 0.0);
    if (is_garbage_probe(c)) c = 0.0;
    float cmax = max(c.r, max(c.g, c.b));
    float cmin = min(c.r, min(c.g, c.b));
    if (cmax > 6.0 * cap && cmin < 0.05 * cmax) c = 0.0;
    float has = max(dot(c, LUMA), 0.0);
    light[at.xy] = pack(c / (1.0 + has / cap));
}
#endif

#ifdef HOLDF
RWTexture2D<float3> reflected_f : register(u0);
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void hold_f(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    reflected_f.GetDimensions(w, h);
    if (at.x >= w || at.y >= h) return;
    float cap = max(air * max(dot(cells[CELLS].rgb, LUMA), title_light()), 1e-6);
    float3 c = reflected_f[at.xy];
    c = (any(isnan(c)) || any(isinf(c))) ? 0.0 : max(c, 0.0);
    if (is_garbage_probe(c)) c = 0.0;
    float cmax = max(c.r, max(c.g, c.b));
    float cmin = min(c.r, min(c.g, c.b));
    if (cmax > 6.0 * cap && cmin < 0.05 * cmax) c = 0.0;
    float has = max(dot(c, LUMA), 0.0);
    reflected_f[at.xy] = c / (1.0 + has / cap);
}
#endif

#ifdef REFLECT
RWTexture2D<float3> reflected : register(u0);
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void reflect_light(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    reflected.GetDimensions(w, h);
    if (at.x >= w || at.y >= h) return;
    float2 size = float2(width, height);
    int2 p = int2((float2(at.xy) + 0.5) * size / float2(w, h));
    float3 c = seen(p, size);
    if (c.z >= 999.0) return;
    float3 l = seen(p + int2(-1, 0), size), r = seen(p + int2(1, 0), size);
    float3 u = seen(p + int2(0, -1), size), d = seen(p + int2(0, 1), size);
    float3 dx = abs(l.z - c.z) < abs(r.z - c.z) ? c - l : r - c;
    float3 dy = abs(u.z - c.z) < abs(d.z - c.z) ? c - u : d - c;
    float3 n = normalize(cross(dy, dx) + float3(0, 0, -1e-9));
    if (dot(n, c) > 0.0) n = -n;
    float3 v = normalize(c);
    float3 ray = v - 2.0 * dot(v, n) * n;
    float2 g = (float2(p) + 0.5) / size * float2(PX, PY) - 0.5;
    int2 g0 = int2(floor(g));
    float2 f = g - float2(g0);
    float4 sr = 0, sg = 0, sb = 0;
    float sum = 0;
    for (int k = 0; k < 4; k++) {
        int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), int2(PX, PY) - 1);
        float z = seen(int2((float2(q) + 0.5) * size / float2(PX, PY)), size).z;
        float2 b = float2(k & 1 ? f.x : 1 - f.x, k >> 1 ? f.y : 1 - f.y);
        float wgt = (b.x * b.y + 1e-3) / (0.02 + abs(z - c.z) / c.z);
        uint at0 = (q.y * PX + q.x) * 3;
        sr += wgt * points[at0];
        sg += wgt * points[at0 + 1];
        sb += wgt * points[at0 + 2];
        sum += wgt;
    }
    float3 all = float3(sr.w, sg.w, sb.w) / sum;
    float3 found = all + 2.0 * float3(dot(sr.xyz, ray), dot(sg.xyz, ray), dot(sb.xyz, ray)) / sum;
    found = clamp(found, 0.1 * all, 3.0 * all);
    found = remembered(found, all, ray);
    found = lerp(found, cells[CELLS].rgb, 0.2) * level;
    found = any(isnan(found)) || any(isinf(found)) ? 0.0 : max(found, 0.0);
    // Cap specular firefly bursts from bright sun/lamp glints.
    float f_luma = dot(found, LUMA);
    if (f_luma > 16.0) found *= 16.0 / f_luma;
    float3 was = reflected[at.xy];
    was = any(isnan(was)) || any(isinf(was)) ? 0.0 : max(was, 0.0);
    // Reject uninitialized/corrupted magenta, green, or electric-blue reflection probes.
    if (is_garbage_probe(was)) was = 0.0;
    float has = dot(was, LUMA);
    was *= min(1.0, dot(found, LUMA) / max(has, 1e-6));
    reflected[at.xy] = lerp(found, was, constant);
}
#endif

#ifdef RAISE
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void raise(uint3 at : SV_DispatchThreadID) {
    float2 size = float2(width, height);
    if (at.x >= width || at.y >= height) return;
    int2 p = int2(at.xy);
    float3 c = seen(p, size);
    float3 l = seen(p + int2(-1, 0), size), r = seen(p + int2(1, 0), size);
    float3 u = seen(p + int2(0, -1), size), d = seen(p + int2(0, 1), size);
    float3 dx = abs(l.z - c.z) < abs(r.z - c.z) ? c - l : r - c;
    float3 dy = abs(u.z - c.z) < abs(d.z - c.z) ? c - u : d - c;
    float3 n = normalize(cross(dy, dx) + float3(0, 0, -1e-9));
    if (dot(n, c) > 0.0) n = -n;
    // How open it is (as in beloooo's cd9f78ce).
    float open = 1.0;
    float px = min(radius * size.y / (2.0 * tan_y * c.z), 128.0);
    float noise = frac(52.9829189 * frac(dot(float2(p), float2(0.06711056, 0.00583715))));
    if (strength > 0.0 && px >= 1.5 && c.z < 400.0) {
        float sum = 0.0;
        const int N = 12;
        for (int i = 0; i < N; i++) {
            float a = i * 2.399963 + noise * 6.2831853;
            float2 o = float2(cos(a), sin(a)) * (sqrt((i + 0.5) / N) * px);
            float3 v = seen(p + int2(round(o)), size) - c;
            float vv = dot(v, v);
            float over = dot(v, n) - 0.004 * c.z - 0.005;
            sum += max(over, 0.0) / sqrt(vv + 1e-6) * saturate(1.0 - vv / (radius * radius));
        }
        open = saturate(1.0 - strength * 2.0 * sum / N);
    }
    float3 found;
    if (constant > 0.0) {
        found = float3(1.0, 0.98, 0.94) * constant * open;
        light[p] = pack(found);
        return;
    }
    // Between the four points around, those at its own depth first; which
    // four is dithered a little.
    float2 g = (float2(p) + 0.5) / size * float2(PX, PY) - 0.5 + (noise - 0.5) * 0.5;
    int2 g0 = int2(floor(g));
    float2 f = g - float2(g0);
    float4 sr = 0, sg = 0, sb = 0;
    float sum = 0;
    for (int k = 0; k < 4; k++) {
        int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), int2(PX, PY) - 1);
        float z = seen(int2((float2(q) + 0.5) * size / float2(PX, PY)), size).z;
        float2 b = float2(k & 1 ? f.x : 1 - f.x, k >> 1 ? f.y : 1 - f.y);
        float w = (b.x * b.y + 1e-3) / (0.02 + abs(z - c.z) / c.z);
        uint at0 = (q.y * PX + q.x) * 3;
        sr += w * points[at0];
        sg += w * points[at0 + 1];
        sb += w * points[at0 + 2];
        sum += w;
    }
    float3 all = float3(sr.w, sg.w, sb.w) / sum;
    found = all + 1.2 * float3(dot(sr.xyz, n), dot(sg.xyz, n), dot(sb.xyz, n)) / sum;
    found = clamp(found, 0.2 * all, 2.5 * all);
    found = remembered(found, all, n);
    found = lerp(found, cells[CELLS].rgb, 0.2) * level * open;
    float3 was = unpack(light[p]);
    // Filter magenta, green, or electric-blue garbage probes left by uninitialized/corrupted memory on AMD.
    if (is_garbage_probe(was)) was = 0.0;
    float left = dot(was, LUMA);
    // What the program left counts as far as it can be true: the sky's light
    // outdoors, not the blocks of other memory.
    // For `fresh` seconds after the light around jumped (a new room) the
    // title's leftover counts for no more than the estimate, then up to
    // `most` times it again: its history holds the place before.
    float ramp = fresh > 0.0 ? saturate(cells[CELLS].a / fresh) : 1.0;
    float estimate = max(dot(found, LUMA), 1e-6);
    // (`anchor`) The title's own light this frame (its median), counted for
    // as much as it can be true (not at first after a jump, as above): what
    // it left counts up to `most` times the estimate or that, whichever is
    // more. Out of doors its light is the sky's whichever way the camera
    // looks; the estimate is only what the screen shows (dark asphalt when
    // looking down), so it alone does not bound it. Indoors it is 0 and all
    // is as the estimate alone made it.
    float typical = title_light() * ramp;
    float top = max(max(estimate * lerp(1.0, most, ramp), typical * most), 1e-6);
    float has = dot(was, LUMA);
    was *= min(1.0, top / max(has, 1e-6));
    // Raised only where the title's light is missing: by the share of the
    // estimate its typical light does not give (all of it indoors), and at
    // pixels far below its typical light (blocks it left black).
    float lack = saturate(1.0 - typical / estimate);
    float hole = typical > 0.0 ? 1.0 - smoothstep(0.05, 0.25, has / typical) : 1.0;
    float3 written = max(was, found * least * max(lack, hole));
    light[p] = pack(written);
    if (probe != 0 && (at.x & 15) == 0 && (at.y & 15) == 0) {
        uint ignored;
        stats.InterlockedAdd(0, 1, ignored);
        stats.InterlockedAdd(4, uint(min(left, 1000.0) * 256.0), ignored);
        stats.InterlockedAdd(8, uint(min(dot(found, LUMA), 1000.0) * 256.0), ignored);
        stats.InterlockedAdd(12, uint(min(dot(written, LUMA), 1000.0) * 256.0), ignored);
    }
}
#endif
"#;

/// Bytes of the cells' buffer and of the points'.
const CELLS: u64 = 64 * 36;
/// The cells, the light around, their places, the memory's numbers (16) and
/// its 256 directions (`MEM`, `BINS`).
const CELL_BYTES: u64 = (2 * CELLS + 1 + 16 + 256) * 16;
const POINT_BYTES: u64 = 160 * 90 * 48;
/// Where the slow mean is among the cells (float4s).
pub(crate) const CELLS_AT: u32 = CELLS as u32;

struct Pass {
    root: ID3D12RootSignature,
    keep: ID3D12PipelineState,
    mean: ID3D12PipelineState,
    place: ID3D12PipelineState,
    gather: ID3D12PipelineState,
    tally: ID3D12PipelineState,
    typical: ID3D12PipelineState,
    remember: ID3D12PipelineState,
    raise: ID3D12PipelineState,
    air: ID3D12PipelineState,
    hold: ID3D12PipelineState,
    hold_f: ID3D12PipelineState,
    reflection: Option<ID3D12PipelineState>,
    cells: ID3D12Resource,
    points: ID3D12Resource,
    stats: ID3D12Resource,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

fn make(
    device: &ID3D12Device,
    buffer: impl Fn(u64) -> Option<ID3D12Resource>,
) -> windows::core::Result<Pass> {
    let filter_blue = u32::from(blue_filter());
    if filter_blue != 0 {
        tracing::info!(
            "diffuse & reflection probe blue filter enabled (VICTORY_AMBIENT_BLUE_FILTER=1)"
        );
    }
    let mut root: Option<ID3D12RootSignature> = None;
    let mut pipeline = |part: &str, entry| -> windows::core::Result<ID3D12PipelineState> {
        let code = crate::host::compile(
            &format!("#define {part}\n#define FILTER_BLUE {filter_blue}\n{SOURCE}"),
            entry,
            s!("cs_5_1"),
        )?;
        // SAFETY: the root signature is inside the shader; plain creations.
        unsafe {
            if root.is_none() {
                root = Some(device.CreateRootSignature(0, &code)?);
            }
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: code.as_ptr().cast(),
                    BytecodeLength: code.len(),
                },
                ..Default::default()
            };
            device.CreateComputePipelineState(&desc)
        }
    };
    let keep = pipeline("KEEP", s!("keep"))?;
    let mean = pipeline("KEEP", s!("mean"))?;
    let place = pipeline("PLACE", s!("place"))?;
    let gather = pipeline("GATHER", s!("gather"))?;
    let tally = pipeline("TITLE", s!("tally"))?;
    let typical = pipeline("TITLE", s!("typical"))?;
    let remember = pipeline("KEEP", s!("remember"))?;
    let raise = pipeline("RAISE", s!("raise"))?;
    let air = pipeline("AIR", s!("clear_air"))?;
    let hold = pipeline("HOLD", s!("hold"))?;
    let hold_f = pipeline("HOLDF", s!("hold_f"))?;
    let reflection = specular().and_then(|_| {
        pipeline("REFLECT", s!("reflect_light"))
            .inspect_err(|e| tracing::warn!(error = %e, "no ambient reflection pass"))
            .ok()
    });
    let made = |bytes| buffer(bytes).ok_or_else(windows::core::Error::empty);
    Ok(Pass {
        root: root.ok_or_else(windows::core::Error::empty)?,
        keep,
        mean,
        place,
        gather,
        tally,
        typical,
        remember,
        raise,
        air,
        hold,
        hold_f,
        reflection,
        cells: made(CELL_BYTES)?,
        points: made(POINT_BYTES)?,
        stats: made(256)?,
    })
}

fn pass() -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| {
        let host = host()?;
        make(&host.device, |bytes| host.uav_buffer(bytes))
            .inspect_err(|e| tracing::warn!(error = %e, "no stand-in for the indirect light"))
            .ok()
    })
    .as_ref()
}

/// The probe's sums and the cells (with the slow mean), once the passes are
/// made and the stand-in is on.
pub(crate) fn probe_buffers() -> Option<(ID3D12Resource, ID3D12Resource)> {
    if !on() {
        return None;
    }
    pass().map(|p| (p.stats.clone(), p.cells.clone()))
}

fn uav_barrier(list: &ID3D12GraphicsCommandList) {
    let barrier = D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        ..Default::default()
    };
    // SAFETY: an open list; the barrier names no resource.
    unsafe { list.ResourceBarrier(&[barrier]) };
}

/// Whether the light of a frame has been kept: the estimate has something
/// to begin with.
static KEPT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// What the passes read and write, as views in the heap the list has set.
pub(crate) struct Views {
    /// The image the title's program just wrote.
    pub(crate) image: D3D12_GPU_DESCRIPTOR_HANDLE,
    /// The scene's depth, for [`Role::Resolve`].
    pub(crate) depth: D3D12_GPU_DESCRIPTOR_HANDLE,
    /// The size of the image, and how many slices it has.
    pub(crate) size: [u32; 2],
    pub(crate) slices: u32,
    pub(crate) depth_size: [u32; 2],
}

/// After the title's program of that role, in `list` with the program's view
/// heap set. Replaces the list's compute root signature and pipeline; false
/// if it recorded nothing.
pub(crate) fn after(list: &HostList, role: Role, views: &Views) -> bool {
    use std::sync::atomic::Ordering;
    let Some(pass) = pass() else { return false };
    let (level, constant) = if role == Role::Miss {
        let Some(settings) = specular() else {
            return false;
        };
        settings
    } else {
        match set() {
            Set::Off => return false,
            Set::Estimate(level) => (level, 0.0f32),
            Set::Constant(level) => (0.0, level),
        }
    };
    if role != Role::Radiance
        && (constant == 0.0 || role == Role::Miss)
        && !KEPT.load(Ordering::Relaxed)
    {
        return false;
    }
    if role == Role::Air && (constant > 0.0 || air() == 0.0) {
        return false;
    }
    if role == Role::Alpha && (constant > 0.0 || alpha() == 0.0) {
        return false;
    }
    if matches!(role, Role::Reflected | Role::ReflectedIn)
        && (constant > 0.0 || reflect_cap() == 0.0)
    {
        return false;
    }
    if role == Role::ReflectedAlpha
        && (constant > 0.0 || reflect_cap() == 0.0 || !reflect_see_through())
    {
        return false;
    }
    let surface = match role {
        Role::Miss => match &pass.reflection {
            Some(p) => p,
            None => return false,
        },
        Role::Reflected | Role::ReflectedIn => &pass.hold,
        Role::ReflectedAlpha => &pass.hold_f,
        _ => &pass.raise,
    };
    static SAID: Mutex<u32> = Mutex::new(0);
    {
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        let bit = 1 << role as u32;
        if *said & bit == 0 {
            *said |= bit;
            tracing::info!(?role, size = ?views.size, level, constant, "a stand-in for the indirect light");
        }
    }
    list.keep(&pass.cells);
    list.keep(&pass.points);
    list.keep(&pass.stats);
    let [strength, radius] = shade();
    let floats = [level, constant, strength, radius, 0.1, 0.45];
    let mut words = [0u32; 33];
    for (to, v) in words.iter_mut().zip(floats) {
        *to = v.to_bits();
    }
    words[6] = views.depth_size[0];
    words[7] = views.depth_size[1];
    words[8] = follow(role).to_bits();
    let (least, most) = bounds();
    words[9] = most.to_bits();
    words[15] = least.to_bits();
    let cap_val = match role {
        Role::Reflected | Role::ReflectedAlpha | Role::ReflectedIn => reflect_cap(),
        Role::Alpha => alpha(),
        _ => air(),
    };
    words[10] = cap_val.to_bits();
    words[11] = u32::from(crate::lightprobe::on());
    words[12] = settle().map_or(0.0, |s| s.jump).to_bits();
    words[13] = settle().map_or(0.0, |s| s.fresh).to_bits();
    words[14] = (frame_ms(role) / 1000.0).to_bits();
    words[16] = filter().to_bits();
    words[17] = u32::from(anchor() && constant == 0.0);
    words[18] = u32::from(calm() && constant == 0.0);
    let remembering = camera().filter(|_| constant == 0.0);
    if let (Some(c), Some(m)) = (remembering, memory()) {
        let floats = [
            m.share, m.fade, c.right[0], c.right[1], c.right[2], c.up[0], c.up[1], c.up[2],
            c.away[0], c.away[1], c.away[2], c.tan[0], c.tan[1],
        ];
        for (to, v) in words[19..32].iter_mut().zip(floats) {
            *to = v.to_bits();
        }
        words[32] = 1;
    }
    let l = &list.list;
    // SAFETY: an open list with the heap of the views set; the title's
    // program has just used both views, so their textures are in the states
    // these views need; buffers the list keeps.
    unsafe {
        uav_barrier(l);
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, 33, words.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(1, views.depth);
        l.SetComputeRootDescriptorTable(2, views.image);
        l.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(5, pass.stats.GetGPUVirtualAddress());
        let run = |pso: &ID3D12PipelineState, x, y, z| {
            l.SetPipelineState(pso);
            l.Dispatch(x, y, z);
            uav_barrier(l);
        };
        match role {
            Role::Radiance => {
                run(&pass.keep, 8, 9, 1);
                run(&pass.mean, 1, 1, 1);
                if remembering.is_some() {
                    run(&pass.remember, 1, 1, 1);
                }
                KEPT.store(true, Ordering::Relaxed);
            }
            Role::Miss => {
                run(&pass.place, 8, 9, 1);
                run(&pass.gather, 20, 45, 1);
                run(
                    surface,
                    views.size[0].div_ceil(8),
                    views.size[1].div_ceil(8),
                    1,
                );
            }
            Role::ScreenHits => unreachable!(),
            Role::Air | Role::Alpha => run(
                &pass.air,
                views.size[0].div_ceil(8),
                views.size[1].div_ceil(8),
                views.slices.div_ceil(2),
            ),
            Role::Reflected | Role::ReflectedAlpha | Role::ReflectedIn => run(
                surface,
                views.size[0].div_ceil(8),
                views.size[1].div_ceil(8),
                1,
            ),
            Role::Resolve => {
                if constant == 0.0 {
                    run(&pass.place, 8, 9, 1);
                    run(&pass.gather, 20, 45, 1);
                    if anchor() {
                        run(&pass.tally, 20, 45, 1);
                        run(&pass.typical, 1, 1, 1);
                    }
                }
                run(
                    surface,
                    views.size[0].div_ceil(8),
                    views.size[1].div_ceil(8),
                    1,
                );
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings() {
        assert_eq!(parse(""), Set::Off);
        assert_eq!(parse("off"), Set::Off);
        assert_eq!(parse("0"), Set::Off);
        assert_eq!(parse("0.8"), Set::Estimate(0.8));
        assert_eq!(parse("constant:0.3"), Set::Constant(0.3));
        assert_eq!(parse("constant:nan"), Set::Off);
    }

    #[test]
    fn the_band_with_rays() {
        assert_eq!(
            parse_band("0.5,1.5"),
            Some(Band {
                least: 0.5,
                most: 1.5,
                level: 0.8
            })
        );
        assert_eq!(
            parse_band("1,1,0.6"),
            Some(Band {
                least: 1.0,
                most: 1.0,
                level: 0.6
            })
        );
        // The top is never under the floor; a missing top is four times.
        assert_eq!(
            parse_band("2,1"),
            Some(Band {
                least: 2.0,
                most: 2.0,
                level: 0.8
            })
        );
        assert_eq!(
            parse_band("0.7"),
            Some(Band {
                least: 0.7,
                most: 4.0,
                level: 0.8
            })
        );
        assert_eq!(parse_band(""), None);
        assert_eq!(parse_band("x,1"), None);
    }

    #[test]
    fn alpha_setting() {
        assert_eq!(alpha_from(""), 0.0);
        assert_eq!(alpha_from("0"), 0.0);
        assert_eq!(alpha_from("-1"), 0.0);
        assert_eq!(alpha_from("nan"), 0.0);
        assert_eq!(alpha_from("inf"), 0.0);
        assert_eq!(alpha_from("off"), 0.0);
        assert_eq!(alpha_from(" 1 "), 1.0);
        assert_eq!(alpha_from("0.75"), 0.75);
    }

    #[test]
    fn roles_by_name() {
        assert_eq!(
            role(b"..CS_ScreenProbes_TemporalResolve_a911b49c_Wrapped.."),
            Some(Role::Resolve)
        );
        assert_eq!(
            role(b"..CS_CacheScreenSpaceRadiance_eed2fc35.."),
            Some(Role::Radiance)
        );
        assert_eq!(
            role(b"CS_AccumulateLocalLightInscatteringVolume_7e2f5eef"),
            Some(Role::Air)
        );
        assert_eq!(
            role(b"..indirect_light_probes:CS_SpatialFilterAlpha_08e7839f_Wrapped.."),
            Some(Role::Alpha)
        );
        assert_eq!(role(b"..CS_VarianceFilterAlpha_b92710bc_Wrapped.."), None);
        assert_eq!(role(b"CS_TemporalResolve"), None);
    }

    /// The passes compile with the system's compiler and the host takes them.
    #[test]
    fn the_passes_build() {
        let Some(host) = host() else {
            return;
        };
        make(&host.device, |bytes| host.uav_buffer(bytes)).expect("the passes");
    }

    type V4 = [f32; 4];

    /// Writes `data` into `buffer` at byte `at` (in the copy-destination state).
    unsafe fn put(
        host: &crate::host::Host,
        cmds: &ID3D12GraphicsCommandList,
        keep: &mut Vec<ID3D12Resource>,
        buffer: &ID3D12Resource,
        at: u64,
        data: &[u8],
    ) {
        let (upload, mapped) = host.upload_buffer(data.len() as u64).unwrap();
        unsafe {
            std::ptr::copy_nonoverlapping(data.as_ptr(), mapped, data.len());
            cmds.CopyBufferRegion(buffer, at, &upload, 0, data.len() as u64);
        }
        keep.push(upload);
    }

    fn bytes(v: &[V4]) -> Vec<u8> {
        v.iter().flatten().flat_map(|f| f.to_ne_bytes()).collect()
    }

    /// A 2D texture of 4-byte texels, all `texel`, in `state`.
    #[allow(clippy::too_many_arguments)]
    unsafe fn texture(
        host: &crate::host::Host,
        cmds: &ID3D12GraphicsCommandList,
        keep: &mut Vec<ID3D12Resource>,
        format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
        (w, h): (u32, u32),
        texel: u32,
        uav: bool,
        state: D3D12_RESOURCE_STATES,
    ) -> ID3D12Resource {
        use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
        let pitch = (w * 4).next_multiple_of(256);
        let (upload, mapped) = host.upload_buffer(u64::from(pitch * h)).unwrap();
        let mut made: Option<ID3D12Resource> = None;
        unsafe {
            for y in 0..h as usize {
                for x in 0..w as usize {
                    mapped
                        .add(y * pitch as usize + x * 4)
                        .cast::<u32>()
                        .write_unaligned(texel);
                }
            }
            host.device
                .CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_DEFAULT,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                        Width: u64::from(w),
                        Height: h,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        Format: format,
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        Flags: if uav {
                            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
                        } else {
                            D3D12_RESOURCE_FLAG_NONE
                        },
                        ..Default::default()
                    },
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut made,
                )
                .unwrap();
            let made = made.unwrap();
            let to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&made),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: 0,
                },
            };
            let from = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&upload),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: format,
                            Width: w,
                            Height: h,
                            Depth: 1,
                            RowPitch: pitch,
                        },
                    },
                },
            };
            cmds.CopyTextureRegion(&to, 0, 0, 0, &from, None);
            cmds.ResourceBarrier(&[crate::host::transition(
                &made,
                D3D12_RESOURCE_STATE_COPY_DEST,
                state,
            )]);
            keep.push(upload);
            made
        }
    }

    fn mapped<T: Copy>(back: &ID3D12Resource, offset: usize, n: usize) -> Vec<T> {
        let mut at = std::ptr::null_mut();
        // SAFETY: a read-back buffer the card has written, at least that long.
        unsafe {
            back.Map(0, None, Some(&mut at)).unwrap();
            let out =
                std::slice::from_raw_parts(at.cast::<u8>().add(offset).cast::<T>(), n).to_vec();
            back.Unmap(0, None);
            out
        }
    }

    /// The shader's `pack` (shared exponent, 9 bits a colour).
    fn pack(c: [f32; 3]) -> u32 {
        let top = c[0].max(c[1]).max(c[2]);
        let mut e = (top.max(1e-9).log2().floor() as i32 + 16).clamp(0, 31);
        let mut scale = 2f32.powi(24 - e);
        if top * scale >= 511.5 {
            e = (e + 1).min(31);
            scale = 2f32.powi(24 - e);
        }
        let m = c.map(|v| ((v * scale + 0.5) as u32).min(511));
        m[0] | m[1] << 9 | m[2] << 18 | (e as u32) << 27
    }

    fn unpack(v: u32) -> [f32; 3] {
        let k = 2f32.powi((v >> 27) as i32 - 24);
        [v & 511, (v >> 9) & 511, (v >> 18) & 511].map(|m| m as f32 * k)
    }

    /// The passes' constants as [`after`] makes them for the estimate at 0.8,
    /// with the two rules as asked; `follow` the share of the way a frame.
    fn words(anchor: bool, calm: bool, follow: f32, jump: f32) -> [u32; 33] {
        let mut w = [0u32; 33];
        for (to, v) in w.iter_mut().zip([0.8f32, 0.0, 0.0, 0.6, 0.1, 0.45]) {
            *to = v.to_bits();
        }
        w[6] = 640;
        w[7] = 360;
        w[8] = follow.to_bits();
        w[9] = 2.2f32.to_bits();
        w[10] = 1.5f32.to_bits();
        w[12] = jump.to_bits();
        w[14] = 0.033f32.to_bits();
        w[15] = 1.0f32.to_bits();
        w[16] = 2.0f32.to_bits();
        w[17] = u32::from(anchor);
        w[18] = u32::from(calm);
        w
    }

    /// Runs `mean` over frames of cells (each frame all CELLS of them), and
    /// gives after each the light around and the scale while rising.
    fn means(calm: bool, follow: f32, frames: &[Vec<V4>]) -> Vec<(V4, f32)> {
        let host = host().unwrap();
        let pass = make(&host.device, |b| host.uav_buffer(b)).expect("the passes");
        let list = host.new_list().unwrap();
        let cmds = &list.list;
        let mut keep = Vec::new();
        let back = host.read_back_buffer(frames.len() as u64 * 32).unwrap();
        // SAFETY: an open list; live buffers and heap.
        let _heap = unsafe {
            let heap = null_tables(host);
            let w = words(false, calm, follow, 0.0);
            cmds.ResourceBarrier(&[crate::host::transition(
                &pass.cells,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )]);
            cmds.ResourceBarrier(&[crate::host::transition(
                &pass.stats,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )]);
            for (i, cells) in frames.iter().enumerate() {
                put(host, cmds, &mut keep, &pass.cells, 0, &bytes(cells));
                cmds.ResourceBarrier(&[crate::host::transition(
                    &pass.cells,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                )]);
                bind(cmds, &pass, &heap, &w);
                cmds.SetPipelineState(&pass.mean);
                cmds.Dispatch(1, 1, 1);
                uav_barrier(cmds);
                cmds.ResourceBarrier(&[
                    crate::host::transition(
                        &pass.cells,
                        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                    ),
                    crate::host::transition(
                        &pass.stats,
                        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                    ),
                ]);
                cmds.CopyBufferRegion(&back, i as u64 * 32, &pass.cells, CELLS * 16, 16);
                cmds.CopyBufferRegion(&back, i as u64 * 32 + 16, &pass.stats, 200, 4);
                cmds.ResourceBarrier(&[
                    crate::host::transition(
                        &pass.cells,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                    ),
                    crate::host::transition(
                        &pass.stats,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    ),
                ]);
            }
            heap
        };
        list.close();
        host.execute(&[&list]);
        // SAFETY: a plain query.
        unsafe { host.device.GetDeviceRemovedReason() }.unwrap();
        (0..frames.len())
            .map(|i| {
                (
                    mapped::<V4>(&back, i * 32, 1)[0],
                    mapped::<f32>(&back, i * 32 + 16, 1)[0],
                )
            })
            .collect()
    }

    /// A heap with a null depth view and a null image, for passes that read
    /// neither.
    unsafe fn null_tables(host: &crate::host::Host) -> ID3D12DescriptorHeap {
        use windows::Win32::Graphics::Dxgi::Common::*;
        unsafe {
            let heap: ID3D12DescriptorHeap = host
                .device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 2,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .unwrap();
            let step = host
                .device
                .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
                as usize;
            let at = heap.GetCPUDescriptorHandleForHeapStart();
            host.device.CreateShaderResourceView(
                None::<&ID3D12Resource>,
                Some(&srv(DXGI_FORMAT_R32_FLOAT)),
                at,
            );
            host.device.CreateUnorderedAccessView(
                None::<&ID3D12Resource>,
                None::<&ID3D12Resource>,
                Some(&D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_UINT,
                    ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                    ..Default::default()
                }),
                D3D12_CPU_DESCRIPTOR_HANDLE { ptr: at.ptr + step },
            );
            heap
        }
    }

    fn srv(
        format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
    ) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
        D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: format,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV {
                    MipLevels: 1,
                    ..Default::default()
                },
            },
        }
    }

    /// The passes' root signature, constants, the heap's two tables and the
    /// buffers, as [`after`] binds them.
    unsafe fn bind(
        cmds: &ID3D12GraphicsCommandList,
        pass: &Pass,
        heap: &ID3D12DescriptorHeap,
        w: &[u32; 33],
    ) {
        unsafe {
            let step = {
                let mut device: Option<ID3D12Device> = None;
                cmds.GetDevice(&mut device).unwrap();
                device
                    .unwrap()
                    .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
            };
            let gpu = heap.GetGPUDescriptorHandleForHeapStart();
            cmds.SetDescriptorHeaps(&[Some(heap.clone())]);
            cmds.SetComputeRootSignature(&pass.root);
            cmds.SetComputeRoot32BitConstants(0, 33, w.as_ptr().cast(), 0);
            cmds.SetComputeRootDescriptorTable(1, gpu);
            cmds.SetComputeRootDescriptorTable(
                2,
                D3D12_GPU_DESCRIPTOR_HANDLE {
                    ptr: gpu.ptr + u64::from(step),
                },
            );
            cmds.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
            cmds.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
            cmds.SetComputeRootUnorderedAccessView(5, pass.stats.GetGPUVirtualAddress());
        }
    }

    fn luma(c: V4) -> f32 {
        0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
    }

    /// A lit window of 1 % of the cells, fifty times as bright as the room:
    /// counted in full it lifts the light around sixfold; with `calm` the
    /// light around stays the room's.
    #[test]
    fn a_bright_window_does_not_light_the_room_on_gpu() {
        if host().is_none() {
            eprintln!("skipping the bright window: no D3D12 device");
            return;
        }
        let room: Vec<V4> = (0..CELLS as usize)
            .map(|i| {
                if i % 100 == 0 {
                    [50.0, 50.0, 50.0, 1.0]
                } else {
                    [0.1, 0.1, 0.1, 1.0]
                }
            })
            .collect();
        let without = luma(means(false, 0.1, std::slice::from_ref(&room))[0].0);
        let with = luma(means(true, 0.1, &[room])[0].0);
        eprintln!(
            "light around with a bright window: {without:.3} without the rule, {with:.3} with it (the room 0.100)"
        );
        assert!(without > 0.5, "counted in full: {without}");
        assert!(with < 0.11, "the room's: {with}");
    }

    /// The light going up threefold and back: with `calm` it rises four
    /// times slower than it falls (falls as before), and the cells are scaled
    /// down to the slow mean while it rises.
    #[test]
    fn the_light_rises_slowly_and_falls_at_once_on_gpu() {
        if host().is_none() {
            eprintln!("skipping slow rises: no D3D12 device");
            return;
        }
        let all = |l: f32| vec![[l, l, l, 1.0]; CELLS as usize];
        let frames = [all(0.1), all(0.3), all(0.3), all(0.1)];
        let f = 0.2;
        let off = means(false, f, &frames);
        let on = means(true, f, &frames);
        let rise = |m: &[(V4, f32)]| luma(m[1].0) - luma(m[0].0);
        let fall = |m: &[(V4, f32)]| luma(m[2].0) - luma(m[3].0);
        eprintln!(
            "rise {:.4} -> {:.4}, fall {:.4} -> {:.4}, scale while rising {:.3}",
            rise(&off),
            rise(&on),
            fall(&off),
            fall(&on),
            on[1].1
        );
        assert!(
            (rise(&off) - 0.2 * f).abs() < 1e-3,
            "as before: {}",
            rise(&off)
        );
        let slow = 0.2 * (1.0 - (1.0 - f).powf(0.25));
        assert!(
            (rise(&on) - slow).abs() < 1e-3 && rise(&on) < 0.3 * rise(&off),
            "slow: {} (asked {slow})",
            rise(&on)
        );
        // From where each was, a fall goes the same share of the way.
        let share = |m: &[(V4, f32)]| fall(m) / (luma(m[2].0) - 0.1);
        assert!(
            (share(&on) - f).abs() < 1e-3 && (share(&off) - f).abs() < 1e-3,
            "falls at once: {} {}",
            share(&on),
            share(&off)
        );
        assert!(
            on[1].1 < 0.5 && off[1].1 == 1.0,
            "scaled down while rising: {} {}",
            on[1].1,
            off[1].1
        );
    }

    /// Out of doors looking down: the title's resolve left the sky's light
    /// (1.0) on everything, the screen's estimate is a hundredth of it. With
    /// `anchor` its median is taken (1 to 2) and what it left stays; without,
    /// it is cut to `most` times the estimate.
    #[test]
    fn the_titles_own_light_is_kept_on_gpu() {
        let Some(host) = host() else {
            eprintln!("skipping the title's light: no D3D12 device");
            return;
        };
        use windows::Win32::Graphics::Dxgi::Common::*;
        let (w, h) = (640u32, 360u32);
        let run = |anchor: bool| -> ([f32; 3], f32, u32) {
            let pass = make(&host.device, |b| host.uav_buffer(b)).expect("the passes");
            let list = host.new_list().unwrap();
            let cmds = &list.list;
            let mut keep = Vec::new();
            let back = host.read_back_buffer(256).unwrap();
            // SAFETY: an open list; live buffers, textures and heap.
            let (_heap, light, image) = unsafe {
                // 2 m away everywhere (inverted depth: near / z).
                let depth = texture(
                    host,
                    cmds,
                    &mut keep,
                    DXGI_FORMAT_R32_FLOAT,
                    (w, h),
                    0.05f32.to_bits(),
                    false,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                );
                let light = texture(
                    host,
                    cmds,
                    &mut keep,
                    DXGI_FORMAT_R32_UINT,
                    (w, h),
                    pack([1.0, 1.0, 1.0]),
                    true,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                );
                let heap: ID3D12DescriptorHeap = host
                    .device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                        NumDescriptors: 2,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        NodeMask: 0,
                    })
                    .unwrap();
                let step = host
                    .device
                    .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
                    as usize;
                let at = heap.GetCPUDescriptorHandleForHeapStart();
                host.device
                    .CreateShaderResourceView(&depth, Some(&srv(DXGI_FORMAT_R32_FLOAT)), at);
                host.device.CreateUnorderedAccessView(
                    &light,
                    None::<&ID3D12Resource>,
                    None,
                    D3D12_CPU_DESCRIPTOR_HANDLE { ptr: at.ptr + step },
                );
                // The light around (the screen's slow mean): 0.01.
                cmds.ResourceBarrier(&[crate::host::transition(
                    &pass.cells,
                    D3D12_RESOURCE_STATE_COMMON,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                )]);
                put(
                    host,
                    cmds,
                    &mut keep,
                    &pass.cells,
                    CELLS * 16,
                    &bytes(&[[0.01, 0.01, 0.01, 5.0]]),
                );
                cmds.ResourceBarrier(&[crate::host::transition(
                    &pass.cells,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                )]);
                let wds = words(anchor, false, 0.1, 3.0);
                bind(cmds, &pass, &heap, &wds);
                if anchor {
                    for (pso, x, y) in [(&pass.tally, 20, 45), (&pass.typical, 1, 1)] {
                        cmds.SetPipelineState(pso);
                        cmds.Dispatch(x, y, 1);
                        uav_barrier(cmds);
                    }
                }
                cmds.SetPipelineState(&pass.raise);
                cmds.Dispatch(w.div_ceil(8), h.div_ceil(8), 1);
                uav_barrier(cmds);
                cmds.ResourceBarrier(&[
                    crate::host::transition(
                        &pass.stats,
                        D3D12_RESOURCE_STATE_COMMON,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                    ),
                    crate::host::transition(
                        &light,
                        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                    ),
                ]);
                cmds.CopyBufferRegion(&back, 0, &pass.stats, 0, 256);
                let image = crate::capture::read_back(&host.device, cmds, &light).unwrap();
                keep.push(depth);
                (heap, light, image)
            };
            list.close();
            host.execute(&[&list]);
            // SAFETY: a plain query.
            unsafe { host.device.GetDeviceRemovedReason() }.unwrap();
            drop(light);
            let (buffer, footprint) = image;
            let row = footprint.Footprint.RowPitch as usize;
            let texel =
                mapped::<u32>(&buffer, footprint.Offset as usize + 180 * row + 320 * 4, 1)[0];
            let stats = mapped::<u32>(&back, 192, 2);
            (unpack(texel), f32::from_bits(stats[0]), stats[1])
        };
        let (kept, typical, places) = run(true);
        let (cut, _, _) = run(false);
        eprintln!(
            "the title's light 1.0: kept {kept:?} (its median {typical}, from {places} places); without the rule {cut:?}"
        );
        assert!(
            (1.0..2.0).contains(&typical) && places == 160 * 90 * 4,
            "median {typical} from {places}"
        );
        assert!(
            kept.iter().all(|v| (v - 1.0).abs() < 0.02),
            "kept: {kept:?}"
        );
        assert!(cut.iter().all(|v| *v < 0.1), "cut to the estimate: {cut:?}");
    }

    /// View constants as the title lays them out for a camera (the first 60
    /// bytes): `right`, `up`, `away` its world directions.
    fn view_bytes(right: [f32; 3], up: [f32; 3], away: [f32; 3], tan: [f32; 2]) -> Vec<u8> {
        let (near, far) = (0.1f32, 4000.0f32);
        let mut w = [0f32; 15];
        w[0] = tan[0];
        w[1] = tan[1];
        w[2] = -near * far / (far - near);
        for i in 0..3 {
            w[4 + 3 * i] = right[i] * tan[0];
            w[5 + 3 * i] = up[i] * tan[1];
            w[6 + 3 * i] = away[i];
        }
        w[13] = near;
        w[14] = far;
        w.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    fn yawed(yaw: f32) -> ([f32; 3], [f32; 3], [f32; 3]) {
        let (s, c) = yaw.sin_cos();
        ([c, 0.0, -s], [0.0, 1.0, 0.0], [s, 0.0, c])
    }

    #[test]
    fn the_camera_is_read_from_the_titles_view_constants() {
        assert_eq!(parse_memory(""), None);
        assert_eq!(parse_memory("0"), None);
        assert_eq!(
            parse_memory("1"),
            Some(Memory {
                share: 1.0,
                fade: 20.0
            })
        );
        assert_eq!(
            parse_memory("3,8"),
            Some(Memory {
                share: 1.0,
                fade: 8.0
            })
        );
        let (r, u, f) = yawed(0.7);
        let c = camera_from_view(&view_bytes(r, u, f, [0.8, 0.45])).expect("a camera");
        let near = |a: [f32; 3], b: [f32; 3]| a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-5);
        assert!(
            near(c.right, r) && near(c.up, u) && near(c.away, f),
            "{c:?}"
        );
        assert_eq!(c.tan, [0.8, 0.45]);
        // Not a perspective view's numbers: none.
        let mut bad = view_bytes(r, u, f, [0.8, 0.45]);
        bad[8..12].copy_from_slice(&5.0f32.to_le_bytes());
        assert_eq!(camera_from_view(&bad), None);
        // Directions not at right angles: none.
        assert_eq!(camera_from_view(&view_bytes(r, r, f, [0.8, 0.45])), None);
        assert_eq!(camera_from_view(&[0u8; 20]), None);
    }

    /// The memory's constants: the share 1, 20 seconds, a camera.
    fn remembering(
        mut w: [u32; 33],
        (r, u, f): ([f32; 3], [f32; 3], [f32; 3]),
        tan: [f32; 2],
    ) -> [u32; 33] {
        let floats = [
            1.0, 20.0, r[0], r[1], r[2], u[0], u[1], u[2], f[0], f[1], f[2], tan[0], tan[1],
        ];
        for (to, v) in w[19..32].iter_mut().zip(floats) {
            *to = f32::to_bits(v);
        }
        w[32] = 1;
        w
    }

    const MEMORY_AT: u64 = (2 * CELLS + 1) * 16;

    type Aim = ([f32; 3], [f32; 3], [f32; 3]);

    /// Frames of cells, each with the camera it was seen by, through `mean`
    /// and (`memory`) `remember`; after each the light around, the screen's
    /// mean and the memory's red harmonics (view space).
    fn remembered_frames(memory: bool, jump: f32, frames: &[(Vec<V4>, Aim)]) -> Vec<[V4; 3]> {
        let host = host().unwrap();
        let pass = make(&host.device, |b| host.uav_buffer(b)).expect("the passes");
        let list = host.new_list().unwrap();
        let cmds = &list.list;
        let mut keep = Vec::new();
        let back = host.read_back_buffer(frames.len() as u64 * 48).unwrap();
        // SAFETY: an open list; live buffers and heap.
        let _heap = unsafe {
            let heap = null_tables(host);
            cmds.ResourceBarrier(&[crate::host::transition(
                &pass.cells,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )]);
            for (i, (cells, camera)) in frames.iter().enumerate() {
                put(host, cmds, &mut keep, &pass.cells, 0, &bytes(cells));
                cmds.ResourceBarrier(&[crate::host::transition(
                    &pass.cells,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                )]);
                let w = remembering(words(false, false, 0.12, jump), *camera, [0.8, 0.45]);
                bind(cmds, &pass, &heap, &w);
                cmds.SetPipelineState(&pass.mean);
                cmds.Dispatch(1, 1, 1);
                uav_barrier(cmds);
                if memory {
                    cmds.SetPipelineState(&pass.remember);
                    cmds.Dispatch(1, 1, 1);
                    uav_barrier(cmds);
                }
                cmds.ResourceBarrier(&[crate::host::transition(
                    &pass.cells,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
                let at = i as u64 * 48;
                cmds.CopyBufferRegion(&back, at, &pass.cells, CELLS * 16, 16);
                cmds.CopyBufferRegion(&back, at + 16, &pass.cells, MEMORY_AT, 32);
                cmds.ResourceBarrier(&[crate::host::transition(
                    &pass.cells,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                )]);
            }
            heap
        };
        list.close();
        host.execute(&[&list]);
        // SAFETY: a plain query.
        unsafe { host.device.GetDeviceRemovedReason() }.unwrap();
        (0..frames.len())
            .map(|i| mapped::<V4>(&back, i * 48, 3).try_into().unwrap())
            .collect()
    }

    /// The cells a camera sees in a room lit by one window (world +x).
    fn room_seen((r, u, f): Aim) -> Vec<V4> {
        let mut seen = Vec::with_capacity(CELLS as usize);
        for cy in 0..36 {
            for cx in 0..64 {
                let a = ((cx as f32 + 0.5) / 64.0 * 2.0 - 1.0) * 0.8;
                let b = (1.0 - (cy as f32 + 0.5) / 36.0 * 2.0) * 0.45;
                let d: [f32; 3] = std::array::from_fn(|i| r[i] * a + u[i] * b + f[i]);
                let n = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
                let l = 0.05 + 2.0 * (d[0] / n).max(0.0).powi(4) + 0.05 * (d[1] / n).max(0.0);
                seen.push([l, 0.95 * l, 0.9 * l, 1.0]);
            }
        }
        seen
    }

    /// The camera turns twice around a room lit by one window, its frame as
    /// the title's view constants give it: the screen's mean swings, the
    /// light around holds with the memory (follows the screen without), and
    /// the memory's direction in the view points at the window.
    #[test]
    fn the_light_around_holds_while_turning_on_gpu() {
        if host().is_none() {
            eprintln!("skipping the memory of light: no D3D12 device");
            return;
        }
        let step = 3.0f32.to_radians();
        let frames: Vec<_> = (0..240)
            .map(|i| {
                let camera = yawed(step * i as f32);
                (room_seen(camera), camera)
            })
            .collect();
        let swing = |got: &[[V4; 3]], at: usize| {
            let l: Vec<f32> = got[120..].iter().map(|g| luma(g[at])).collect();
            l.iter().copied().fold(0.0f32, f32::max) / l.iter().copied().fold(f32::MAX, f32::min)
        };
        let without = remembered_frames(false, 3.0, &frames);
        let with = remembered_frames(true, 3.0, &frames);
        let (screen, before, after) = (swing(&with, 1), swing(&without, 0), swing(&with, 0));
        eprintln!(
            "second turn, highest over lowest: screen {screen:.2}, light around without the memory {before:.2}, with {after:.2}"
        );
        assert!(screen > 3.0, "the screen swings: {screen}");
        assert!(
            before > 2.0,
            "without the memory the light around swings: {before}"
        );
        assert!(after < 1.3, "with it, it holds: {after}");
        for (i, g) in with.iter().enumerate().skip(120) {
            let (r, _, f) = yawed(step * i as f32);
            let d = g[2];
            let n = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
            // The window (world +x) in the view: (right.x, up.x, away.x).
            let toward = (d[0] * r[0] + d[2] * f[0]) / n;
            assert!(toward > 0.8, "frame {i}: direction {d:?}");
        }
    }

    /// A bright first frame (a loading screen, the sky), then a dim room
    /// looked at from one place: the light around comes down to the room's
    /// within two seconds, though no jump is taken (directions never seen
    /// count for nothing).
    #[test]
    fn a_bright_first_frame_does_not_stay_on_gpu() {
        if host().is_none() {
            eprintln!("skipping the first frame: no D3D12 device");
            return;
        }
        let camera = yawed(0.3);
        let mut frames = vec![(vec![[10.0, 10.0, 10.0, 1.0]; CELLS as usize], camera)];
        frames.extend((0..60).map(|_| (vec![[0.1, 0.1, 0.1, 1.0]; CELLS as usize], camera)));
        let got = remembered_frames(true, 0.0, &frames);
        let last = luma(got[60][0]);
        eprintln!(
            "light around after a bright first frame: {:.3} then {:.3} after 60 frames (the room 0.1)",
            luma(got[0][0]),
            last
        );
        assert!(last < 0.15, "the room's: {last}");
    }
}
