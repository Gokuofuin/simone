//! The title's world detail and density, lowered by the layer so that the
//! title draws and simulates less world in a frame.
//!
//! Two kinds of control. The density of the people and of the vehicles
//! that the title puts into the world by itself is a product of factors
//! behind four small getters of the title: the layer multiplies each
//! result by a scale from 0 to 1 (`SIMONE_PED_DENSITY`,
//! `SIMONE_VEHICLE_DENSITY`). The distance scale of the level-of-detail
//! system is a field of the title's settings block (`lod_scale` in
//! `crate::settings`), but the system's start-up writes 1 over the value
//! that the settings apply gave it: the layer keeps the value of the block
//! ([`hold_lod_scale`]) and writes it again after the start-up
//! ([`held_lod_scale`]).
//!
//! The hooks: `apps/simone` `hooks.rs` `detail`. Their table:
//! `simone_game::hooks::Detail`. With no switch set and `lod_scale` at
//! default, no value of the title changes.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

/// The switch of the density of people.
pub const PED_DENSITY: &str = "SIMONE_PED_DENSITY";
/// The switch of the density of vehicles.
pub const VEHICLE_DENSITY: &str = "SIMONE_VEHICLE_DENSITY";

/// A density scale from the text of a switch: a number from 0 to 1.
/// `None` for all other text (also for a number that is not finite).
pub fn scale(text: &str) -> Option<f32> {
    let v = text.trim().parse::<f32>().ok()?;
    (0.0..=1.0).contains(&v).then_some(v)
}

/// What a density switch asks for: `None` when it is not set, when its
/// text is not a scale, or when the scale is 1 (the title's own density).
fn wanted(var: &str, text: Option<&str>) -> Option<f32> {
    let text = text?;
    match scale(text) {
        Some(v) if v < 1.0 => Some(v),
        Some(_) => None,
        None => {
            tracing::warn!("detail: {var}={text} is not a number from 0 to 1, not used");
            None
        }
    }
}

fn switch(var: &'static str, slot: &'static OnceLock<Option<f32>>) -> Option<f32> {
    *slot.get_or_init(|| wanted(var, std::env::var(var).ok().as_deref()))
}

/// The scale on the title's density of people, if `SIMONE_PED_DENSITY`
/// sets one below 1.
pub fn ped_density() -> Option<f32> {
    static SLOT: OnceLock<Option<f32>> = OnceLock::new();
    switch(PED_DENSITY, &SLOT)
}

/// The scale on the title's density of vehicles, if
/// `SIMONE_VEHICLE_DENSITY` sets one below 1.
pub fn vehicle_density() -> Option<f32> {
    static SLOT: OnceLock<Option<f32>> = OnceLock::new();
    switch(VEHICLE_DENSITY, &SLOT)
}

/// A density of the title with the layer's scale on it. A value of the
/// title that is not a number stays as it is.
pub fn scaled(title: f32, scale: f32) -> f32 {
    if title.is_nan() { title } else { title * scale }
}

/// The bits of the level-of-detail distance scale that the layer put
/// into the title's settings block, 0 for none (the scale is above 0).
static LOD_SCALE: AtomicU32 = AtomicU32::new(0);

/// The settings apply put this distance scale of the layer's into the
/// title's settings block (`None`: the block has the title's own).
pub fn hold_lod_scale(value: Option<f32>) {
    let bits = match value {
        Some(v) if v.is_finite() && v > 0.0 => v.to_bits(),
        _ => 0,
    };
    LOD_SCALE.store(bits, Relaxed);
}

/// The distance scale to write again after the start-up of the title's
/// level-of-detail system, if the layer's settings give one.
pub fn held_lod_scale() -> Option<f32> {
    match LOD_SCALE.load(Relaxed) {
        0 => None,
        bits => Some(f32::from_bits(bits)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_density_scale_is_a_number_from_0_to_1() {
        assert_eq!(scale("0"), Some(0.0));
        assert_eq!(scale(" 0.5 "), Some(0.5));
        assert_eq!(scale("1"), Some(1.0));
        assert_eq!(scale("1.0"), Some(1.0));
        assert_eq!(scale("1.01"), None);
        assert_eq!(scale("-0.1"), None);
        assert_eq!(scale("half"), None);
        assert_eq!(scale(""), None);
        assert_eq!(scale("NaN"), None);
        assert_eq!(scale("inf"), None);
    }

    #[test]
    fn a_switch_that_is_not_set_or_is_1_changes_nothing() {
        assert_eq!(wanted(PED_DENSITY, None), None);
        assert_eq!(wanted(PED_DENSITY, Some("1")), None);
        assert_eq!(wanted(PED_DENSITY, Some("2")), None);
        assert_eq!(wanted(PED_DENSITY, Some("off")), None);
        assert_eq!(wanted(VEHICLE_DENSITY, Some("0.25")), Some(0.25));
        assert_eq!(wanted(VEHICLE_DENSITY, Some("0")), Some(0.0));
    }

    #[test]
    fn the_scale_multiplies_the_title_density() {
        assert_eq!(scaled(1.0, 0.5), 0.5);
        assert_eq!(scaled(0.8, 0.25), 0.2);
        assert_eq!(scaled(0.0, 0.5), 0.0);
        assert_eq!(scaled(3.0, 0.0), 0.0);
        assert!(scaled(f32::NAN, 0.5).is_nan());
    }

    #[test]
    fn the_held_distance_scale_is_the_last_one_given() {
        // One test owns the static: the steps run in order.
        hold_lod_scale(None);
        assert_eq!(held_lod_scale(), None);
        hold_lod_scale(Some(0.5));
        assert_eq!(held_lod_scale(), Some(0.5));
        hold_lod_scale(Some(1.0));
        assert_eq!(held_lod_scale(), Some(1.0));
        hold_lod_scale(Some(0.0));
        assert_eq!(held_lod_scale(), None);
        hold_lod_scale(Some(f32::NAN));
        assert_eq!(held_lod_scale(), None);
        hold_lod_scale(Some(0.75));
        hold_lod_scale(None);
        assert_eq!(held_lod_scale(), None);
    }
}
