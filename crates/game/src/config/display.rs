use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AntiAliasing {
    #[serde(rename = "off")]
    Off,
    #[serde(rename = "fxaa")]
    Fxaa,
    #[serde(rename = "msaa4x")]
    Msaa4x,
    #[serde(rename = "msaa4x+fxaa")]
    Msaa4xFxaa,
}

impl AntiAliasing {
    pub const ALL: [AntiAliasing; 4] = [Self::Off, Self::Fxaa, Self::Msaa4x, Self::Msaa4xFxaa];

    pub fn msaa_samples(self) -> u32 {
        match self {
            Self::Msaa4x | Self::Msaa4xFxaa => 4,
            Self::Off | Self::Fxaa => 1,
        }
    }

    pub fn fxaa(self) -> bool {
        matches!(self, Self::Fxaa | Self::Msaa4xFxaa)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Fxaa => "FXAA",
            Self::Msaa4x => "MSAA 4x",
            Self::Msaa4xFxaa => "MSAA 4x + FXAA",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AspectPreset {
    #[serde(rename = "16:9")]
    Ratio16x9,
    #[serde(rename = "16:10")]
    Ratio16x10,
    #[serde(rename = "21:9")]
    Ratio21x9,
    #[serde(rename = "4:3")]
    Ratio4x3,
    Auto,
}

impl AspectPreset {
    pub const ALL: [AspectPreset; 5] = [Self::Ratio16x9, Self::Ratio16x10, Self::Ratio21x9, Self::Ratio4x3, Self::Auto];

    pub fn ratio(self) -> f32 {
        match self {
            Self::Auto | Self::Ratio16x9 => 16.0 / 9.0,
            Self::Ratio16x10 => 16.0 / 10.0,
            Self::Ratio21x9 => 21.0 / 9.0,
            Self::Ratio4x3 => 4.0 / 3.0,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto (Match Window)",
            Self::Ratio16x9 => "16:9",
            Self::Ratio16x10 => "16:10",
            Self::Ratio21x9 => "21:9",
            Self::Ratio4x3 => "4:3",
        }
    }

    pub fn from_ratio(ratio: f32) -> Option<Self> {
        Self::ALL.into_iter().find(|p| (p.ratio() - ratio).abs() < 0.01)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Anisotropy {
    #[serde(rename = "off")]
    Off,
    #[serde(rename = "2x")]
    X2,
    #[serde(rename = "4x")]
    X4,
    #[serde(rename = "8x")]
    X8,
    #[serde(rename = "16x")]
    X16,
}

impl Anisotropy {
    pub const ALL: [Anisotropy; 5] = [Self::Off, Self::X2, Self::X4, Self::X8, Self::X16];

    pub fn level(self) -> u16 {
        match self {
            Self::Off => 1,
            Self::X2 => 2,
            Self::X4 => 4,
            Self::X8 => 8,
            Self::X16 => 16,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::X2 => "2x",
            Self::X4 => "4x",
            Self::X8 => "8x",
            Self::X16 => "16x",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "0" | "1" | "off" | "none" | "false" => Some(Self::Off),
            "2" | "2x" => Some(Self::X2),
            "4" | "4x" => Some(Self::X4),
            "8" | "8x" => Some(Self::X8),
            "16" | "16x" => Some(Self::X16),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HudAspectPreset {
    #[serde(rename = "anchored")]
    Anchored,
    #[serde(rename = "centered")]
    Centered,
    #[serde(rename = "stretched")]
    Stretched,
}

impl HudAspectPreset {
    pub const ALL: [HudAspectPreset; 3] = [Self::Anchored, Self::Centered, Self::Stretched];

    pub fn runtime_mode(self) -> runtime::widescreen_ui::HudAspect {
        match self {
            Self::Anchored => runtime::widescreen_ui::HudAspect::Anchored,
            Self::Centered => runtime::widescreen_ui::HudAspect::Centered,
            Self::Stretched => runtime::widescreen_ui::HudAspect::Stretched,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Anchored => "Anchored",
            Self::Centered => "4:3 Safe",
            Self::Stretched => "Stretched",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "anchored" | "widescreen" | "edge" => Some(Self::Anchored),
            "centered" | "4:3" | "safe" => Some(Self::Centered),
            "stretched" | "off" | "0" => Some(Self::Stretched),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum FpsLimit {
    #[serde(rename = "60")]
    Fps60,
    #[serde(rename = "120")]
    Fps120,
    #[serde(rename = "144")]
    Fps144,
    #[serde(rename = "165")]
    Fps165,
    #[serde(rename = "240")]
    Fps240,
    #[default]
    #[serde(rename = "uncapped")]
    Uncapped,
}

impl FpsLimit {
    pub const ALL: [FpsLimit; 6] =
        [Self::Fps60, Self::Fps120, Self::Fps144, Self::Fps165, Self::Fps240, Self::Uncapped];

    pub fn target_fps(self) -> Option<u32> {
        match self {
            Self::Fps60 => Some(60),
            Self::Fps120 => Some(120),
            Self::Fps144 => Some(144),
            Self::Fps165 => Some(165),
            Self::Fps240 => Some(240),
            Self::Uncapped => None,
        }
    }

    pub fn allows_high_fps(self) -> bool {
        self != Self::Fps60
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Fps60 => "60 FPS",
            Self::Fps120 => "120 FPS",
            Self::Fps144 => "144 FPS",
            Self::Fps165 => "165 FPS",
            Self::Fps240 => "240 FPS",
            Self::Uncapped => "Uncapped",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "60" | "60fps" => Some(Self::Fps60),
            "120" | "120fps" => Some(Self::Fps120),
            "144" | "144fps" => Some(Self::Fps144),
            "165" | "165fps" => Some(Self::Fps165),
            "240" | "240fps" => Some(Self::Fps240),
            "0" | "uncapped" | "unlimited" | "max" | "auto" => Some(Self::Uncapped),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DisplayConfig {
    pub fullscreen: bool,
    pub window_width: u32,
    pub window_height: u32,
    pub aspect: AspectPreset,
    pub hud_aspect: HudAspectPreset,
    #[serde(serialize_with = "short_f32")]
    pub fov_scale: f32,
    pub res_scale: u32,
    pub anti_aliasing: AntiAliasing,
    pub anisotropy: Anisotropy,
    /// HD texture packs from `textures/` (or `ER_TEXTURE_DIR`).
    pub custom_textures: bool,
    pub sharp_filter: bool,
    pub vsync: bool,
    pub fps_limit: FpsLimit,
    pub show_fps: bool,
}

impl Default for DisplayConfig {
    fn default() -> Self {
        DisplayConfig {
            fullscreen: false,
            window_width: 1280,
            window_height: 720,
            aspect: AspectPreset::Ratio16x9,
            hud_aspect: HudAspectPreset::Anchored,
            fov_scale: 1.0,
            res_scale: 2,
            anti_aliasing: AntiAliasing::Off,
            anisotropy: Anisotropy::Off,
            custom_textures: true,
            sharp_filter: false,
            vsync: true,
            fps_limit: FpsLimit::Uncapped,
            show_fps: false,
        }
    }
}
