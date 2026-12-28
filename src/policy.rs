//! Decides how fast a fan should spin. Pure logic, no hardware access.

use crate::{
    app_settings::FanControlMode,
    config::{CurvePoint, HysteresisState, interpolate_curve_points},
    fan_control::FanControlAction,
    smc_controller::FanInfo,
};

/// Lowest and highest temperature the user can choose for full speed.
pub const FULL_SPEED_TEMP_RANGE_C: std::ops::RangeInclusive<f64> = 50.0..=100.0;

/// Width of the ramp from quiet to full speed.
const RAMP_WIDTH_C: f64 = 25.0;
/// Load at the middle of the ramp. Slightly below linear keeps the fans calmer
/// at moderate temperatures.
const RAMP_MIDDLE_LOAD: f64 = 0.45;

#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    pub requested_rpm: Option<u32>,
    pub action: FanControlAction,
}

/// The adaptive ramp as (temperature, load), where load 0 is the quiet minimum
/// of a fan and 1 its maximum.
pub fn adaptive_ramp(max_temp_c: f64) -> [(f64, f64); 3] {
    let end = max_temp_c.max(*FULL_SPEED_TEMP_RANGE_C.start());
    let start = (end - RAMP_WIDTH_C).max(35.0);
    [
        (start, 0.0),
        (start + (end - start) * 0.5, RAMP_MIDDLE_LOAD),
        (end, 1.0),
    ]
}

/// Load for a temperature on the adaptive ramp.
pub fn adaptive_load(max_temp_c: f64, temp_c: f64) -> f64 {
    let ramp = adaptive_ramp(max_temp_c);
    if temp_c <= ramp[0].0 {
        return ramp[0].1;
    }
    for pair in ramp.windows(2) {
        let [(left_temp, left_load), (right_temp, right_load)] = [pair[0], pair[1]];
        if temp_c <= right_temp {
            let t = (temp_c - left_temp) / (right_temp - left_temp);
            return left_load + (right_load - left_load) * t;
        }
    }
    1.0
}

/// Position of a speed within the range of a fan, from 0 to 1.
pub fn load_of(fan: &FanInfo, rpm: f64) -> f64 {
    let range = fan.max_rpm - fan.min_rpm;
    if range <= 0.0 {
        return 0.0;
    }
    ((rpm - fan.min_rpm) / range).clamp(0.0, 1.0)
}

fn adaptive_points(fan: &FanInfo, max_temp_c: f64) -> Vec<CurvePoint> {
    let min_rpm = fan.min_rpm.max(1.0);
    let max_rpm = fan.max_rpm.max(min_rpm);
    adaptive_ramp(max_temp_c)
        .into_iter()
        .map(|(temp_c, load)| CurvePoint {
            temp_c,
            rpm: (min_rpm + (max_rpm - min_rpm) * load).round() as u32,
        })
        .collect()
}

/// Picks the action for one fan. `temp_c` is the temperature it follows, if any
/// sensor could be read.
pub fn decide(
    mode: &FanControlMode,
    fan: &FanInfo,
    temp_c: Option<f64>,
    hysteresis: &mut HysteresisState,
) -> Decision {
    let release = Decision {
        requested_rpm: None,
        action: FanControlAction::Auto {
            fan_index: fan.index,
        },
    };
    let set = |rpm: u32| {
        let rpm = fan.clamp_rpm(rpm);
        Decision {
            requested_rpm: Some(rpm),
            action: FanControlAction::SetTargetRpm {
                fan_index: fan.index,
                rpm,
            },
        }
    };

    let (points, hysteresis_c) = match mode {
        FanControlMode::Auto => return release,
        FanControlMode::Max => return set(fan.max_rpm.round() as u32),
        FanControlMode::Fixed { rpm } => return set(*rpm),
        FanControlMode::Adaptive {
            max_temp_c,
            hysteresis_c,
            ..
        } => (adaptive_points(fan, *max_temp_c), *hysteresis_c),
        FanControlMode::Curve {
            points,
            hysteresis_c,
            ..
        } => (points.clone(), *hysteresis_c),
    };

    // Without a temperature the last speed could be far too low, so macOS is the
    // safer choice.
    match temp_c.and_then(|temp_c| Some((temp_c, interpolate_curve_points(&points, temp_c)?))) {
        Some((temp_c, rpm)) => set(hysteresis.apply(temp_c, rpm, hysteresis_c)),
        None => {
            *hysteresis = HysteresisState::default();
            release
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_settings::FanControlMode;

    fn fan() -> FanInfo {
        FanInfo {
            index: 1,
            actual_rpm: 2500.0,
            min_rpm: 2000.0,
            max_rpm: 6000.0,
            safe_rpm: None,
            target_rpm: 2500.0,
            mode: 1,
            target_data_type: "flt".to_owned(),
        }
    }

    fn adaptive_rpm(temp_c: f64) -> Option<u32> {
        decide(
            &FanControlMode::default(),
            &fan(),
            Some(temp_c),
            &mut HysteresisState::default(),
        )
        .requested_rpm
    }

    #[test]
    fn adaptive_mode_ramps_from_quiet_to_full_speed() {
        // The default reaches full speed at 75 degrees.
        assert_eq!(adaptive_rpm(30.0), Some(2000));
        assert_eq!(adaptive_rpm(50.0), Some(2000));
        assert_eq!(adaptive_rpm(62.5), Some(3800));
        assert_eq!(adaptive_rpm(75.0), Some(6000));
        assert_eq!(adaptive_rpm(99.0), Some(6000));
    }

    #[test]
    fn chart_and_fan_follow_the_same_ramp() {
        for temp_c in [40.0, 55.0, 61.0, 62.5, 70.0, 75.0, 80.0] {
            let rpm = f64::from(adaptive_rpm(temp_c).unwrap());
            assert!((load_of(&fan(), rpm) - adaptive_load(75.0, temp_c)).abs() < 0.001);
        }
    }

    #[test]
    fn ramp_stays_ordered_across_the_whole_range() {
        for max_temp_c in [0.0, 50.0, 60.0, 75.0, 100.0] {
            let ramp = adaptive_ramp(max_temp_c);
            assert!(ramp.windows(2).all(|pair| pair[0].0 < pair[1].0));
        }
    }

    #[test]
    fn unreadable_sensor_returns_the_fan_to_macos() {
        let decision = decide(
            &FanControlMode::default(),
            &fan(),
            None,
            &mut HysteresisState::default(),
        );
        assert_eq!(decision.action, FanControlAction::Auto { fan_index: 1 });
    }

    #[test]
    fn max_and_system_ignore_temperature() {
        let mut hysteresis = HysteresisState::default();
        assert_eq!(
            decide(&FanControlMode::Max, &fan(), None, &mut hysteresis).requested_rpm,
            Some(6000)
        );
        assert_eq!(
            decide(&FanControlMode::Auto, &fan(), Some(90.0), &mut hysteresis).action,
            FanControlAction::Auto { fan_index: 1 }
        );
    }
}
