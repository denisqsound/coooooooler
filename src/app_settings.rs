use crate::config::{CurvePoint, TargetSelector, normalize_curve_points};
use anyhow::{Context, Result};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppSettings {
    #[serde(default = "default_refresh_interval_ms")]
    pub refresh_interval_ms: u64,
    /// Keeps steering the fans from the menu bar after the window is closed.
    #[serde(default = "default_true")]
    pub keep_in_menu_bar: bool,
    /// Whether all fans share one mode and one curve.
    #[serde(default = "default_true")]
    pub link_fans: bool,
    #[serde(default)]
    pub fans: Vec<FanSettings>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FanSettings {
    pub label: String,
    #[serde(default)]
    pub mode: FanControlMode,
    /// The adaptive setup to come back to from another mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_adaptive: Option<FanControlMode>,
}

/// The modes a user can choose between.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModeKind {
    Adaptive,
    System,
    Max,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FanControlMode {
    Adaptive {
        target: TargetSelector,
        max_temp_c: f64,
        hysteresis_c: f64,
    },
    Auto,
    Max,
    Fixed {
        rpm: u32,
    },
    Curve {
        target: TargetSelector,
        hysteresis_c: f64,
        points: Vec<CurvePoint>,
    },
}

impl FanControlMode {
    pub fn kind(&self) -> ModeKind {
        match self {
            Self::Auto => ModeKind::System,
            Self::Max => ModeKind::Max,
            Self::Adaptive { .. } | Self::Fixed { .. } | Self::Curve { .. } => ModeKind::Adaptive,
        }
    }
}

impl ModeKind {
    pub const ALL: [Self; 3] = [Self::Adaptive, Self::System, Self::Max];

    pub fn label(self) -> &'static str {
        match self {
            Self::Adaptive => "Adaptive",
            Self::System => "System",
            Self::Max => "Max",
        }
    }
}

impl FanSettings {
    fn select_mode(&mut self, kind: ModeKind) {
        if self.mode.kind() == kind {
            return;
        }
        let next = match kind {
            ModeKind::Adaptive => self.last_adaptive.take().unwrap_or_default(),
            ModeKind::System => FanControlMode::Auto,
            ModeKind::Max => FanControlMode::Max,
        };
        let previous = std::mem::replace(&mut self.mode, next);
        if previous.kind() == ModeKind::Adaptive {
            self.last_adaptive = Some(previous);
        }
    }
}

impl Default for FanControlMode {
    fn default() -> Self {
        Self::Adaptive {
            target: default_target_selector(),
            max_temp_c: default_max_temp_c(),
            hysteresis_c: default_hysteresis_c(),
        }
    }
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            refresh_interval_ms: default_refresh_interval_ms(),
            keep_in_menu_bar: true,
            link_fans: true,
            fans: Vec::new(),
        }
    }
}

impl AppSettings {
    pub fn settings_path() -> Result<PathBuf> {
        let project_dirs = ProjectDirs::from("com", "denisqsound", "apple-silicon-fan-control")
            .context("failed to resolve Application Support directory")?;
        Ok(project_dirs.config_dir().join("settings.yaml"))
    }

    pub fn load(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("failed to read settings file `{}`", path.display()))?;
        let mut settings: Self = serde_yaml::from_str(&raw)
            .with_context(|| format!("failed to parse settings file `{}`", path.display()))?;
        settings.normalize()?;
        Ok(settings)
    }

    /// Loads saved settings. A file that cannot be read is kept as
    /// `settings.invalid.yaml`, because the next change overwrites the original.
    pub fn load_or_default(path: &Path) -> (Self, Option<anyhow::Error>) {
        if !path.exists() {
            return (Self::default(), None);
        }
        match Self::load(path) {
            Ok(settings) => (settings, None),
            Err(err) => {
                let _ = fs::copy(path, path.with_file_name("settings.invalid.yaml"));
                (Self::default(), Some(err))
            }
        }
    }

    pub fn save(&mut self, path: &Path) -> Result<()> {
        self.normalize()?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).with_context(|| {
                format!("failed to create settings directory `{}`", parent.display())
            })?;
        }
        let yaml = serde_yaml::to_string(self).context("failed to serialize settings")?;
        // Renamed into place, so that a crash cannot leave a truncated file.
        let staged = path.with_extension("yaml.new");
        fs::write(&staged, yaml)
            .and_then(|()| fs::rename(&staged, path))
            .with_context(|| format!("failed to write settings file `{}`", path.display()))?;
        Ok(())
    }

    /// Turns shared control on or off. Turning it on copies the setup of `source`
    /// to every other fan.
    pub fn set_link_fans(&mut self, link: bool, source: usize) {
        self.link_fans = link;
        if link && let Some(source) = self.fans.get(source).cloned() {
            for fan in &mut self.fans {
                fan.mode = source.mode.clone();
                fan.last_adaptive = source.last_adaptive.clone();
            }
        }
    }

    /// Switches one fan to another mode, or all fans when they are linked.
    pub fn select_mode(&mut self, fan_index: usize, kind: ModeKind) {
        for fan in self.edited_fans(fan_index) {
            fan.select_mode(kind);
        }
    }

    pub fn select_mode_for_all(&mut self, kind: ModeKind) {
        for fan in &mut self.fans {
            fan.select_mode(kind);
        }
    }

    /// Changes the setup of one fan, or of all fans when they are linked.
    pub fn set_mode(&mut self, fan_index: usize, mode: &FanControlMode) {
        for fan in self.edited_fans(fan_index) {
            fan.mode = mode.clone();
        }
    }

    fn edited_fans(&mut self, fan_index: usize) -> impl Iterator<Item = &mut FanSettings> {
        let linked = self.link_fans;
        self.fans
            .iter_mut()
            .enumerate()
            .filter(move |(index, _)| linked || *index == fan_index)
            .map(|(_, fan)| fan)
    }

    /// Matches the settings to the fans this Mac has.
    pub fn sync_with_fans(&mut self, fan_count: usize) {
        self.fans.truncate(fan_count);

        for (index, fan) in self.fans.iter_mut().enumerate() {
            if fan.label.trim().is_empty() {
                fan.label = default_fan_label(index);
            }
            if !matches!(
                fan.mode,
                FanControlMode::Adaptive { .. } | FanControlMode::Auto | FanControlMode::Max
            ) {
                fan.mode = FanControlMode::default();
            }
        }
        for index in self.fans.len()..fan_count {
            self.fans.push(FanSettings {
                label: default_fan_label(index),
                mode: FanControlMode::default(),
                last_adaptive: None,
            });
        }

        // Files from before 0.2.0 have no `link_fans`, and linking fans that
        // were set up differently would silently drop one of the setups.
        if self
            .fans
            .windows(2)
            .any(|pair| pair[0].mode != pair[1].mode)
        {
            self.link_fans = false;
        }
    }

    fn normalize(&mut self) -> Result<()> {
        if self.refresh_interval_ms == 0 {
            self.refresh_interval_ms = default_refresh_interval_ms();
        }

        for fan in &mut self.fans {
            if fan.label.trim().is_empty() {
                fan.label = "Fan".to_owned();
            }

            if let FanControlMode::Adaptive {
                max_temp_c,
                hysteresis_c,
                ..
            } = &mut fan.mode
            {
                if *max_temp_c <= 0.0 {
                    *max_temp_c = default_max_temp_c();
                }
                if *hysteresis_c < 0.0 {
                    *hysteresis_c = default_hysteresis_c();
                }
            } else if let FanControlMode::Curve { points, .. } = &mut fan.mode {
                normalize_curve_points(points)?;
            }
        }

        Ok(())
    }
}

fn default_fan_label(index: usize) -> String {
    format!("Fan {}", index + 1)
}

const fn default_true() -> bool {
    true
}

const fn default_refresh_interval_ms() -> u64 {
    1_500
}

fn default_target_selector() -> TargetSelector {
    TargetSelector {
        sensor: None,
        group: Some("all_cpu_candidates".to_owned()),
        reduce: crate::config::ReduceOp::Max,
    }
}

const fn default_max_temp_c() -> f64 {
    75.0
}

const fn default_hysteresis_c() -> f64 {
    2.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn two_fans(first: FanControlMode, second: FanControlMode) -> AppSettings {
        AppSettings {
            fans: [first, second]
                .into_iter()
                .map(|mode| FanSettings {
                    label: "Fan".to_owned(),
                    mode,
                    last_adaptive: None,
                })
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn settings_from_older_versions_still_load() {
        let mut settings: AppSettings = serde_yaml::from_str(
            "refresh_interval_ms: 4350
fans:
- label: Fan 1
  mode:
    type: adaptive
    target: {sensor: null, group: all_cpu_candidates, reduce: max}
    max_temp_c: 80.0
    hysteresis_c: 2.0
- label: Fan 2
  mode:
    type: max
",
        )
        .unwrap();
        settings.sync_with_fans(2);

        assert_eq!(settings.refresh_interval_ms, 4350);
        assert!(settings.keep_in_menu_bar);
        assert!(!settings.link_fans, "different modes must stay separate");
        assert_eq!(settings.fans[1].mode, FanControlMode::Max);
    }

    #[test]
    fn linked_fans_change_together() {
        let mut settings = two_fans(FanControlMode::Auto, FanControlMode::Auto);
        settings.select_mode(1, ModeKind::Max);
        assert_eq!(settings.fans[0].mode, FanControlMode::Max);

        settings.set_link_fans(false, 0);
        settings.select_mode(1, ModeKind::System);
        assert_eq!(settings.fans[0].mode, FanControlMode::Max);
        assert_eq!(settings.fans[1].mode, FanControlMode::Auto);

        settings.set_link_fans(true, 1);
        assert_eq!(settings.fans[0].mode, FanControlMode::Auto);
    }

    #[test]
    fn adaptive_setup_survives_a_detour_through_other_modes() {
        let tuned = FanControlMode::Adaptive {
            target: default_target_selector(),
            max_temp_c: 88.0,
            hysteresis_c: 4.0,
        };
        let mut settings = two_fans(tuned.clone(), FanControlMode::Auto);
        settings.select_mode_for_all(ModeKind::Max);
        settings.select_mode_for_all(ModeKind::System);
        settings.select_mode_for_all(ModeKind::Adaptive);

        assert_eq!(settings.fans[0].mode, tuned);
        assert_eq!(settings.fans[1].mode, FanControlMode::default());
    }

    #[test]
    fn unreadable_settings_are_kept_aside() {
        let dir = std::env::temp_dir().join(format!("coooooooler-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.yaml");
        fs::write(&path, "fans: 12").unwrap();

        let (_, err) = AppSettings::load_or_default(&path);
        assert!(err.is_some());
        assert_eq!(
            fs::read_to_string(dir.join("settings.invalid.yaml")).unwrap(),
            "fans: 12"
        );

        AppSettings::default().save(&path).unwrap();
        assert!(AppSettings::load_or_default(&path).1.is_none());
        fs::remove_dir_all(&dir).unwrap();
    }
}
