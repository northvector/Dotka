//! The rows in F10. The game definitions own the values and how they apply.
use std::borrow::Cow;

use larp_game::settings::{Choice, Page, Setting};
use crate::settings::definitions;

use crate::modules::gameinput::mnk;
use crate::modules::gameinput::remap::Set;

use super::controls::Id;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tab {
    Graphics,
    Display,
    Controls,
    KeyBindings,
    Controller,
    DualSense,
    Advanced,
}

impl Tab {
    pub(super) const ALL: [Tab; 7] = [
        Self::Graphics, Self::Display, Self::Controls, Self::KeyBindings, Self::Controller, Self::DualSense,
        Self::Advanced,
    ];

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Graphics => "Graphics",
            Self::Display => "Display",
            Self::Controls => "Controls",
            Self::KeyBindings => "Key bindings",
            Self::Controller => "Controller",
            Self::DualSense => "DualSense",
            Self::Advanced => "Advanced",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Item {
    Option(&'static str),
    Control(Id),
    /// One of [`PAD_ACTIONS`], or [`RESET_BUTTONS`].
    Pad(u8),
}

pub(super) struct Group {
    pub title: &'static str,
    pub note: Option<&'static str>,
    pub major: bool,
    pub items: &'static [Item],
}

const fn group(title: &'static str, items: &'static [Item]) -> Group {
    Group { title, items, note: None, major: false }
}

/// What the DualSense tab says at its top while no PlayStation controller is
/// connected.
pub(super) const FOR_PLAYSTATION: &str = "For PlayStation controllers.";

/// What only PlayStation controllers have. The text of what a PS4 controller
/// can use too says so; the rest needs a DualSense.
const PLAYSTATION: &[Group] = &[
    group("Controller", &[
        Item::Option("controller_connection"), Item::Option("controller_vibration_strength"),
        Item::Option("controller_haptics_boost"),
        Item::Option("controller_trigger_strength"), Item::Option("controller_trigger_aim"),
        Item::Option("controller_trigger_shoot"), Item::Option("controller_trigger_brake"),
        Item::Option("controller_trigger_gas"), Item::Option("controller_trigger_stiffness"),
    ]),
    group("Sound and light", &[
        Item::Option("controller_speaker"), Item::Option("controller_speaker_volume"),
        Item::Option("controller_mute_button"), Item::Option("controller_speaker_phone"),
        Item::Option("controller_cop_scanner"), Item::Option("controller_light_bar"),
        Item::Option("controller_light_bar_color"), Item::Option("controller_light_bar_jason"),
        Item::Option("controller_light_bar_lucia"), Item::Option("controller_wanted_stars"),
    ]),
    group("Touchpad", &[
        Item::Option("controller_touchpad"), Item::Option("controller_touchpad_sensitivity"),
        Item::Option("controller_touchpad_invert"), Item::Option("controller_swipe_up"),
        Item::Option("controller_swipe_up_hold"), Item::Option("controller_swipe_down"),
        Item::Option("controller_swipe_down_hold"), Item::Option("controller_swipe_left"),
        Item::Option("controller_swipe_left_hold"), Item::Option("controller_swipe_right"),
        Item::Option("controller_swipe_right_hold"),
    ]),
];

/// Whether a setting can do something in this run. One whose controller is not
/// connected still shows.
pub(super) fn usable(key: &str) -> bool {
    match key {
        // Not with the adaptive triggers turned off in the launcher.
        "controller_trigger_aim" | "controller_trigger_shoot" | "controller_trigger_brake" | "controller_trigger_gas"
        | "controller_trigger_stiffness" => cfg!(test) || crate::modules::gameinput::adaptive_triggers_available(),
        _ => true,
    }
}

/// One trigger's own strength, which is Trigger strength's until it is set.
pub(super) fn follows_trigger_strength(def: &Setting) -> bool {
    def.target.layer_default() == Some("match trigger strength")
}

/// "light bar color" as "Light bar color".
pub(super) fn capital(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |c| c.to_uppercase().chain(chars).collect())
}

pub(super) fn groups(tab: Tab) -> &'static [Group] {
    match tab {
        Tab::Graphics => &[IMAGE, SMOOTHNESS, DETAIL, EFFECTS, EXPERIMENTAL],
        Tab::Display => &[SCREEN, BRIGHTNESS, CAMERA, OVERLAYS],
        Tab::Controls => CONTROLS,
        Tab::KeyBindings => BINDINGS,
        Tab::Controller => BUTTONS,
        Tab::DualSense => PLAYSTATION,
        Tab::Advanced => &[RENDERING, OVERRIDES, SHADOWS, LIGHTING, WATER, TEXTURES, WORLD],
    }
}

const OVERRIDES: Group = Group {
    title: "Engine overrides",
    note: Some("Console settings that were never tested on PC. Some do nothing, and some can break the picture."),
    major: true,
    items: &[],
};

const CONTROLS: &[Group] = &[
    group("Mouse", &[
        Item::Control(Id::AimSensitivity),
        Item::Control(Id::StickSensitivity),
        Item::Control(Id::InvertY),
        Item::Control(Id::WheelWeaponSwitch),
    ]),
    group("Keyboard", &[
        Item::Control(Id::SprintMode),
        Item::Control(Id::NativeActions),
        Item::Control(Id::AutoPadLayout),
        Item::Control(Id::PromptStyle),
    ]),
    group("Driving", &[
        Item::Control(Id::KeyboardDriving),
        Item::Control(Id::VehicleAutoCenter),
        Item::Control(Id::GasRamp),
    ]),
    group("Aircraft", &[Item::Control(Id::AircraftBumperYaw), Item::Control(Id::AircraftTenkeyless)]),
    CONTROLLER,
];

// Resolve names at compile time so rearranging mnk::CONTROLS cannot move a binding to the wrong group.
const fn bind(key: &str) -> Item {
    let mut i = 0;
    while i < mnk::CONTROLS.len() {
        let candidate = mnk::CONTROLS[i].key.as_bytes();
        if candidate.len() == key.len() {
            let mut j = 0;
            while j < key.len() && candidate[j] == key.as_bytes()[j] {
                j += 1;
            }
            if j == key.len() {
                return Item::Control(Id::Bind(i));
            }
        }
        i += 1;
    }
    panic!("unknown binding")
}

const BINDINGS: &[Group] = &[
    group("On foot", &[
        bind("MoveUp"), bind("MoveDown"), bind("MoveLeft"), bind("MoveRight"),
        bind("A"), bind("X"), bind("LS"), bind("RS"), bind("Dive"), bind("Sprint"),
    ]),
    group("Combat", &[
        bind("RT"), bind("LT"), bind("B"), bind("LB"), bind("RB"),
        bind("QuickThrow"), bind("SwitchShoulder"), bind("Focus"),
    ]),
    group("Vehicles", &[
        bind("Y"), bind("Handbrake"), bind("Horn"), bind("Headlights"), bind("VehicleAim"),
    ]),
    group("Aircraft", &[
        bind("AircraftYawLeft"), bind("AircraftYawRight"), bind("AircraftPitchForward"),
        bind("AircraftPitchBack"), bind("AircraftGear"), bind("AircraftRollLeft"),
        bind("AircraftRollRight"), bind("AircraftFire"),
    ]),
    group("Phone and menus", &[
        bind("DpadRight"), bind("DpadUp"), bind("View"), bind("Menu"), bind("DpadDown"), bind("DpadLeft"),
    ]),
    group("Minigames", &[
        bind("RightStickMouse"), bind("LookUp"), bind("LookDown"), bind("LookLeft"), bind("LookRight"),
    ]),
    group("Defaults", &[Item::Control(Id::ResetDefaults)]),
];

/// What works with every controller. The sticks are in the Controls tab.
///
/// Each row is an action of the game, as the Key bindings tab lists them: the
/// row shows which buttons do it now in its set (see
/// `crate::modules::gameinput::remap::Set`) and binds another (see
/// `change::bind_button`). Swimming is on foot: the game does not say when the
/// player swims.
const BUTTONS: &[Group] = &[
    group("On foot", &[Item::Pad(0), Item::Pad(1), Item::Pad(2), Item::Pad(3), Item::Pad(4), Item::Pad(5), Item::Pad(6)]),
    group("Combat", &[Item::Pad(7), Item::Pad(8), Item::Pad(9), Item::Pad(10), Item::Pad(11)]),
    group("Driving", &[
        Item::Pad(12), Item::Pad(13), Item::Pad(14), Item::Pad(15), Item::Pad(16), Item::Pad(17), Item::Pad(18),
        Item::Pad(19), Item::Pad(20), Item::Pad(21),
    ]),
    Group {
        title: "Flying",
        note: Some(FLYING),
        major: false,
        items: &[
            Item::Pad(22), Item::Pad(23), Item::Pad(24), Item::Pad(25), Item::Pad(26), Item::Pad(27), Item::Pad(28),
            Item::Pad(29),
        ],
    },
    Group {
        title: "Boats and swimming",
        note: Some(SWIMMING),
        major: false,
        items: &[
            Item::Pad(30), Item::Pad(31), Item::Pad(32), Item::Pad(33), Item::Pad(34), Item::Pad(35), Item::Pad(36),
            Item::Pad(37),
        ],
    },
    group("Phone and menus", &[Item::Pad(38), Item::Pad(39), Item::Pad(40), Item::Pad(41)]),
    group("DualSense Edge", &[
        Item::Option("controller_edge_left_paddle"), Item::Option("controller_edge_right_paddle"),
        Item::Option("controller_edge_left_fn"), Item::Option("controller_edge_right_fn"),
    ]),
    group("Defaults", &[Item::Pad(RESET_BUTTONS)]),
];

/// Under Flying.
const FLYING: &str = "Aircraft bumper yaw (Controls) puts yaw on L1/R1, fire on Cross and the weapon wheel on Square.";
/// Under Boats and swimming.
const SWIMMING: &str = "Swimming uses your On foot buttons. Changing one here changes it on foot too.";

/// The row that puts every action back on its own button, in every set.
pub(super) const RESET_BUTTONS: u8 = u8::MAX;

/// The words of row `at` of the Controller tab.
pub(super) fn pad_words(at: u8) -> Words {
    match PAD_ACTIONS.get(usize::from(at)) {
        Some(a) => a.words,
        None => Words {
            label: "Reset controller buttons",
            about: "Puts every action back on its own button, on foot and in every vehicle.",
        },
    }
}

/// A row of the Controller tab: an action, the set of buttons it is done with
/// (`None`: every set alike), and the button that does it by default, in the
/// order remapping has.
#[derive(Clone, Copy, Debug)]
pub(super) struct PadAction {
    pub words: Words,
    pub set: Option<Set>,
    pub button: usize,
}

impl PadAction {
    /// The same action while "Aircraft bumper yaw" is on: L1 and R1 turn the
    /// nose and Cross fires, so those are the buttons the row is about.
    pub(super) const fn with_bumper_yaw(self) -> Self {
        let button = match (self.set, self.button) {
            (Some(Set::Fly), 2) => 4,
            (Some(Set::Fly), 1) => 5,
            (Some(Set::Fly), 5) => 0,
            (_, button) => button,
        };
        Self { button, ..self }
    }
}

/// What binding an action row does, after what the action is.
macro_rules! pad {
    ($label:literal, $set:expr, $button:literal, $about:literal) => {
        PadAction {
            words: Words {
                label: $label,
                about: concat!(
                    $about,
                    " Press Cross or Enter, then the new button; Esc or 5 seconds cancels. Its old button takes what \
                     the new one did. Only while you play."
                ),
            },
            set: $set,
            button: $button,
        }
    };
}

/// The Controller tab's actions, by their [`Item::Pad`] number.
pub(super) const PAD_ACTIONS: &[PadAction] = &[
    pad!("Sprint / Confirm", Some(Set::Foot), 0, "Sprint on foot, swim faster and confirm."),
    pad!("Jump / Climb", Some(Set::Foot), 2, "Jump and climb on foot."),
    pad!("Crouch", Some(Set::Foot), 8, "Crouch on foot."),
    pad!("Look behind", Some(Set::Foot), 9, "Look behind on foot."),
    pad!("Enter vehicle", Some(Set::Foot), 3, "Get into a vehicle."),
    pad!("Interact", Some(Set::Foot), 13, "Interact, and the partner menu."),
    pad!("D-pad left", Some(Set::Foot), 12, "The left contextual action on foot."),
    pad!("Fire", Some(Set::Foot), 7, "Fire or attack."),
    pad!("Aim", Some(Set::Foot), 6, "Aim."),
    pad!("Reload / Cancel", Some(Set::Foot), 1, "Reload, cancel and melee."),
    pad!("Weapon wheel", Some(Set::Foot), 4, "Hold it for the weapon wheel."),
    pad!("Take cover", Some(Set::Foot), 5, "Take cover."),
    pad!("Accelerate", Some(Set::Drive), 7, "Accelerate in a car or on a bike."),
    pad!("Brake", Some(Set::Drive), 6, "Brake in a car or on a bike."),
    pad!("Handbrake", Some(Set::Drive), 0, "The handbrake."),
    pad!("Horn", Some(Set::Drive), 8, "The horn."),
    pad!("Fire from vehicle", Some(Set::Drive), 5, "Fire from a car or a bike."),
    pad!("Weapon wheel", Some(Set::Drive), 4, "Hold it for the weapon wheel while driving."),
    pad!("Look behind", Some(Set::Drive), 9, "Look behind while driving."),
    pad!("Radio", Some(Set::Drive), 12, "The radio."),
    pad!("Headlights", Some(Set::Drive), 13, "The headlights."),
    pad!("Exit vehicle", Some(Set::Drive), 3, "Get out of a car or off a bike."),
    pad!("Throttle / Accelerate", Some(Set::Fly), 7, "Throttle in a plane, a helicopter or a blimp."),
    pad!("Yaw left", Some(Set::Fly), 2, "Turn the nose left."),
    pad!("Yaw right", Some(Set::Fly), 1, "Turn the nose right."),
    pad!("Fire", Some(Set::Fly), 5, "Fire the aircraft's weapons."),
    pad!("Landing gear", Some(Set::Fly), 8, "Raise and lower the landing gear."),
    pad!("Exit aircraft", Some(Set::Fly), 3, "Get out of the aircraft."),
    pad!("Drone up", Some(Set::Drone), 7, "Fly a drone up. Drones have their own buttons."),
    pad!("Drone down", Some(Set::Drone), 6, "Fly a drone down. Drones have their own buttons."),
    pad!("Accelerate", Some(Set::Boat), 7, "Accelerate a boat."),
    pad!("Brake", Some(Set::Boat), 6, "Brake a boat."),
    pad!("Boat jump", Some(Set::Boat), 2, "Jump with a boat."),
    pad!("Horn", Some(Set::Boat), 8, "The boat's horn."),
    pad!("Fire from boat", Some(Set::Boat), 5, "Fire from a boat."),
    pad!("Look behind", Some(Set::Boat), 9, "Look behind in a boat."),
    pad!("Exit boat", Some(Set::Boat), 3, "Get out of the boat."),
    pad!("Swim faster", Some(Set::Foot), 0, "Swim faster. The same button as Sprint / Confirm on foot."),
    pad!("Phone", None, 10, "Open the phone. Up in menus. In every seat."),
    pad!("Quick navigation", None, 11, "Hold it for quick navigation. In every seat."),
    pad!("Map", None, 15, "Open the map. In every seat."),
    pad!("Pause menu", None, 14, "Open the pause menu. In every seat."),
];

#[derive(Clone, Copy, Debug)]
pub(super) struct Words {
    pub label: &'static str,
    pub about: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind { Stepper, Switch, Slider, Fixed }

struct Entry {
    words: Words,
    kind: Kind,
    visible: fn(&dyn Fn(&str) -> f64) -> bool,
    descending: bool,
}

const fn row(label: &'static str, about: &'static str) -> Entry {
    Entry { words: Words { label, about }, kind: Kind::Stepper, visible: |_| true, descending: false }
}

impl Entry {
    const fn when(mut self, visible: fn(&dyn Fn(&str) -> f64) -> bool) -> Self {
        self.visible = visible;
        self
    }

    const fn slider(mut self) -> Self {
        self.kind = Kind::Slider;
        self
    }

    const fn reverse(mut self) -> Self {
        self.descending = true;
        self
    }
}

// Keep each key in one place, both for the ordered group and for lookup by key.
macro_rules! options {
    ($($group:ident($title:literal) { $($key:literal => $row:expr,)+ })+) => {
        $(const $group: Group = group($title, &[$(Item::Option($key)),+]);)+

        fn entry(key: &str) -> Option<Entry> {
            match key {
                $($($key => Some(const { $row }),)+)+
                _ => None,
            }
        }
    };
}

options! {
    IMAGE("Image quality") {
        "upscaler" => row("Upscaling",
            "Rebuilds a sharp image from fewer pixels. TAAU is the game's own upscaler. DLSS needs an RTX GPU."),
        "upscaler_mode" => row("Upscaling mode",
            "Lower modes render fewer pixels for more FPS. Native renders at full resolution.")
            .when(|v| v("upscaler") > 0.0),
        "upscaler_sharpening" => row("Sharpness",
            "Raise it for crisper detail. Too high adds bright halos around edges.")
            .slider().when(|v| v("upscaler") > 0.0),
        "upscaler_sharpener" => row("Sharpening filter",
            "RCAS and NIS work with DLSS and FSR. CAS needs DLSS.")
            .when(|v| v("upscaler") > 0.0 && v("upscaler_sharpening") > 0.0),
        "ray_reconstruction" => row("Ray Reconstruction",
            "Uses DLSS to clean up noise in ray-traced reflections and shadows. Uses more VRAM."),
        "raw_reflections" => row("Raw reflections",
            "Sharper, fuller reflections, especially on water. Costs some FPS. If they fail, most of that stays until a restart. Needs DLSS with Ray Reconstruction, and both stay on while raw reflections run.")
            .when(|v| v("upscaler") == 1.0 && v("ray_reconstruction") > 0.0),
    }
    SMOOTHNESS("Smoothness and response") {
        "frame_generation" => row("Frame generation",
            "Adds frames for smoother motion. Needs DLSS, FSR or XeSS upscaling. It adds input delay, so turn it on \
             when the game already runs at 40 FPS or more."),
        "frame_generator" => row("Frame generation type",
            "DLSS works on RTX 40 and 50. On RTX 20 and 30 it needs Unlock frame generation or DLSS INT8 in the \
             launcher. FSR and XeSS give 2x on NVIDIA and AMD GPUs. XeSS applies after a restart.")
            .when(|v| v("frame_generation") > 0.0),
        "reflex" => row("NVIDIA Reflex",
            "Makes the game react faster to your input. Boost also keeps the GPU clock high, which uses more power."),
        "frame_warp" => row("Reflex Frame Warp",
            "Experimental. Shifts each frame to your latest aim. Needs an RTX GPU and an upscaler. Works with DLSS \
             frame generation or with frame generation off."),
        "frame_pacing" => row("Smooth frame pacing",
            "Keeps frames evenly spaced when the game runs below the frame rate limit. May add a little input delay."),
    }
    DETAIL("Detail") {
        "texture_detail" => row("Texture quality",
            "Lower this first if you run out of VRAM. Each step down halves the resolution of streamed textures.")
            .reverse(),
        "texture_sharpness" => row("Texture sharpness",
            "Sharp keeps fine texture detail when upscaling. Choose Soft if metal grating or fabric shimmers. Applies \
             after a restart.")
            .reverse(),
        "anisotropic_filtering" => row("16x anisotropic filtering",
            "Keeps roads, floors and walls sharp when seen at a low angle. Off uses the game's own, lower levels. Applies \
             after a restart, which prepares some shaders again."),
        "full_reflections" => row("Full-detail reflections",
            "Reflections in water and glass look sharper. Costs some FPS. Applies after a restart."),
        "draw_scale" => row("Draw distance",
            "How far away objects and grass keep their detail. Below 100%, the game also hides more small objects.")
            .slider(),
        "crowd_density" => row("Pedestrian density", "Fewer pedestrians take load off the CPU in busy areas.").slider(),
        "traffic_density" => row("Traffic density",
            "Fewer moving and parked vehicles take load off the CPU in busy areas.").slider(),
    }
    EFFECTS("Effects") {
        "motion_blur" => row("Motion blur", "Blurs fast movement."),
        "depth_of_field" => row("Depth of field", "Blurs whatever is outside the camera's focus, mostly in cutscenes."),
        "color_filter" => row("Colour filter",
            "Reduces the yellow cast in the picture. 0% leaves it unchanged; 100% gives the strongest correction.").slider(),
        "vignette" => row("Vignette", "Darkens the corners of the screen."),
        "aim_vignette" => row("Aim and speed vignette", "Darkens the corners while you aim or drive fast."),
        "dark_edges" => row("Dark screen edges",
            "Darkens the borders of the picture. If the edges look blocky with this off, turn it back on."),
        "heat_haze" => row("Heat haze", "Shimmer above hot roads and engines."),
        "rain_fix" => row("Rain fix",
            "Brings back missing rain in free roam. Missions and cutscenes keep their own rain."),
    }
    EXPERIMENTAL("Experimental") {
        "neural_rendering" => row("Neural Rendering",
            "DLSS 5 lighting for RTX GPUs. Needs Windows and an upscaler. Uses a lot of GPU power and VRAM. \
             Download the runtimes on the launcher's System page first."),
        "neural_rendering_scale" => row("Neural Rendering resolution",
            "Lower values reduce GPU work and soften fine detail. Your display resolution stays the same.")
            .slider().when(|v| v("neural_rendering") > 0.0),
        "neural_rendering_passes" => row("Neural Rendering passes",
            "Extra passes cost GPU time and VRAM. Cards with 8 GB or low available memory run at 1x even when you choose 2x or 3x.")
            .when(|v| v("neural_rendering") > 0.0),
        "neural_rendering_style" => row("Neural Rendering style",
            "Natural keeps the game's exposure and colours. Standard and cinematic add stronger contrast and shadow darkening.")
            .when(|v| v("neural_rendering") > 0.0),
        "neural_rendering_strength" => row("Neural Rendering strength",
            "Blends the neural picture with the game's own picture in linear light. Lower values keep more of the original lighting.")
            .slider().when(|v| v("neural_rendering") > 0.0),
        "neural_rendering_detail" => row("Neural Rendering detail",
            "Fine surface detail and micro-contrast added by DLSS 5. Lower values reduce sharpening without lowering resolution.")
            .slider().when(|v| v("neural_rendering") > 0.0),
        "neural_rendering_local_tone" => row("Neural Rendering local tone",
            "Local contrast and tone mapping strength applied by DLSS 5 (default 0%). Updates live without recreating the model.")
            .slider().when(|v| v("neural_rendering") > 0.0),
        "neural_rendering_skin_detail" => row("Neural Rendering skin detail",
            "Detail strength on character skin: Auto follows the model default, or set 0% to 100% live without recreating the model.")
            .when(|v| v("neural_rendering") > 0.0),
        "neural_rendering_auto_mask" => row("Neural Rendering auto mask",
            "Lets DLSS 5 automatically mask characters and foreground elements (default on). Updates live.")
            .when(|v| v("neural_rendering") > 0.0),
        "neural_rendering_preset" => row("Neural Rendering preset",
            "Model variant: Auto lets the driver choose, A is the main model, and B is the lighter, faster model.")
            .when(|v| v("neural_rendering") > 0.0),
    }
    SCREEN("Screen") {
        "display_mode" => row("Display mode", "Alt+Enter switches between them while you play."),
        "resolution" => row("Resolution",
            "The game sets this once when it starts. Change it in the launcher before you play."),
        "frame_rate" => row("Frame rate limit",
            "A steady lower limit can feel smoother than a higher frame rate that jumps around."),
    }
    BRIGHTNESS("Brightness and HDR") {
        "gamma" => row("Gamma", "Higher values look darker.").slider().when(|v| v("hdr") == 0.0),
        "hdr" => row("HDR", "Turn on HDR in the Windows display settings first."),
        "hdr_peak_brightness" => row("Peak brightness",
            "Set this to your display's maximum brightness. Too high can turn highlights plain white.")
            .slider().when(|v| v("hdr") > 0.0),
        "hdr_brightness" => row("Picture brightness", "Overall brightness in HDR.").slider().when(|v| v("hdr") > 0.0),
        "hdr_black_level" => row("Black level", "Lower it for deeper blacks. Raise it if dark areas lose detail.")
            .slider().when(|v| v("hdr") > 0.0),
        "hdr_paper_white" => row("HUD brightness", "Brightness of the HUD, the menus and these overlays.")
            .slider().when(|v| v("hdr") > 0.0),
    }
    CAMERA("Camera") {
        "first_person" => row("First-person view",
            "Shows your character's view on foot and in vehicles. \
             Requires game version 1.0.2.1."),
        "first_person_fov" => row("First-person field of view",
            "How wide the view is, measured horizontally at 16:9. Zoom still works.")
            .slider().when(|v| v("first_person") > 0.0),
    }
    OVERLAYS("Overlays") {
        "menu_key" => row("Settings menu key", "Open or close settings. Reset to restore F10."),
        "first_person_key" => row("First-person key", "Choose Off to free F7 for another action."),
        "perf_overlay" => row("Performance overlay",
            "Show a compact frame rate display or detailed performance statistics."),
        "panel_scale" => row("Performance overlay size",
            "Size of the performance overlay. Large sizes shrink to fit your screen.").slider(),
        "panel_key" => row("Performance overlay key",
            "Cycle the performance overlay between Off, Simple and Full. Choose Off to disable the shortcut."),
        "panel_position" => row("Performance overlay position",
            "Choose which corner of the screen shows the performance overlay."),
        "menu_scale" => row("Settings menu size",
            "Resize the settings menu and its text. The menu stays centered.").slider(),
        "overlay_opacity" => row("Overlay opacity",
            "Lower values show more of the game behind the performance overlay, settings and notices. Text stays solid.").slider(),
        "perf_alerts" => row("Performance alerts",
            "Auto warns you when VRAM, memory or shader compilation lowers your FPS. \
             Always shows what is holding your FPS back at the top of the screen."),
    }
    CONTROLLER("Controller") {
        "left_stick_sensitivity" => row("Left stick sensitivity",
            "Below 100% also reduces movement speed and steering at full tilt.").slider(),
        "left_stick_curve" => row("Left stick response", "Quadratic gives finer control near the center of the stick."),
        "right_stick_sensitivity" => row("Right stick sensitivity",
            "Below 100% also lowers the top turn speed.").slider(),
        "right_stick_curve" => row("Right stick response",
            "Quadratic gives finer control near the center of the stick."),
    }
    RENDERING("Rendering") {
        "scaling_mode" => row("Render scale", "Render resolution when upscaling is TAAU.")
            .slider().when(|v| v("upscaler") == 0.0),
        "taa" => row("Temporal anti-aliasing",
            "Smooths jagged edges by blending several frames. Set to 0 to turn it off."),
        "motion_blur_limit" => row("Motion blur limit", "The longest streak the blur can make.")
            .when(|v| v("motion_blur") > 0.0),
        "motion_blur_scale" => row("Motion blur strength", "How strong the blur is.")
            .when(|v| v("motion_blur") > 0.0),
        "frame_warp_reach" => row("Frame Warp reach",
            "The most Frame Warp can turn the view in one frame. Above 1.9° the screen edges can blur.")
            .when(|v| v("frame_warp") > 0.0),
        "sync_interval" => row("Sync interval",
            "How many display refreshes each frame lasts. Only sets the frame rate when the game's limit is zero."),
    }
    SHADOWS("Shadows and ray tracing") {
        "directional_shadow_quality" => row("Sun shadows", "Quality of the sun's shadows."),
        "local_shadow_quality" => row("Local light shadows", "Quality of shadows cast by nearby lights."),
        "rt_directional_shadows" => row("Ray-traced sun shadows", "Quality of ray-traced shadows cast by the sun."),
        "rt_local_shadows" => row("Ray-traced local shadows", "Quality of ray-traced shadows cast by nearby lights."),
        "rt_lod_light_shadows" => row("Ray-traced distant lights",
            "Uses ray tracing for shadows cast by distant lights."),
        "rt_dynamic_shadows" => row("Ray-traced moving shadows", "Uses ray tracing for shadows of moving objects."),
        "bvh_quality" => row("Ray-tracing detail",
            "Quality of the structures the game uses to trace rays through the scene."),
        "directional_screen_space_shadow_quality" => row("On-screen sun shadows",
            "Quality of sun shadows calculated from what is visible on screen."),
        "world_height_shadow_quality" => row("Terrain shadows",
            "Quality of shadows calculated from the height of the terrain."),
        "shadow_alpha_shadow_quality" => row("See-through shadows", "Quality of shadows cast by see-through surfaces."),
        "shadow_alpha_tinted_shadows" => row("Tinted shadows", "Lets see-through surfaces tint their shadows."),
        "shadow_grass_shadows" => row("Grass shadows", "Quality of shadows cast by grass."),
        "shadow_long_shadows" => row("Long shadows", "Lets objects cast long shadows."),
        "shadow_particle_shadows" => row("Particle shadows", "Lets particles cast shadows."),
        "shadow_soft_shadows" => row("Soft shadows", "Quality of the soft edges of shadows."),
    }
    LIGHTING("Lighting and fog") {
        "global_illumination_quality" => row("Global illumination", "Quality of light that bounces off surfaces."),
        "volumetrics_quality" => row("Fog and light shafts", "Quality of effects such as fog and shafts of light."),
        "lighting_quality" => row("Lighting", "Quality of the lighting in the scene."),
        "volumetrics_lighting_quality" => row("Fog lighting",
            "Quality of the lighting in fog and other effects in the air."),
        "volumetrics_raymarch_resolution_unclamped" => row("Uncapped fog resolution",
            "Removes the resolution limit when tracing light through fog and similar effects."),
        "alpha_transmission" => row("Light through thin surfaces",
            "Quality of light passing through leaves, cloth and other thin surfaces."),
        "subsurface_scatter_quality" => row("Light under the skin",
            "Quality of light scattered just below surfaces such as skin."),
        "lens_flares_screen_res_div_exponent" => row("Lens flare resolution",
            "Resolution of lens flares as a fraction of the screen size.").reverse(),
        "timecycle_quality" => row("Time of day",
            "Quality of lighting and other effects that change with the time of day."),
    }
    WATER("Water and reflections") {
        "water_quality" => row("Water", "Quality of the water in the scene."),
        "reflection_quality" => row("Reflections", "Quality of reflections."),
        "mirror_quality" => row("Mirrors", "Quality of reflections in mirrors."),
        "water_lighting_quality" => row("Water lighting", "Quality of the lighting on water."),
        "water_reflection_res_x" => row("Water reflection width", "Width of the reflection on water, in pixels."),
        "water_reflection_res_y" => row("Water reflection height", "Height of the reflection on water, in pixels."),
        "water_reflection_ssr" => row("On-screen reflections on water",
            "Uses what is visible on screen to draw reflections on water."),
        "water_simulation_quality" => row("Water movement", "Quality of the water simulation."),
        "water_surface_wave_sim_quality" => row("Surface waves", "Quality of waves on the surface of the water."),
        "water_tessellation_quality" => row("Water surface detail",
            "How finely the game divides the water surface into shapes."),
        "ssro_sample_count" => row("Reflection and shading samples",
            "How many samples the game takes from the screen for reflections and shading where light is blocked."),
    }
    TEXTURES("Textures and distance") {
        "grass_lod" => row("Grass distance", "How far away grass keeps its detail.").slider(),
        "lod_scale" => row("Object distance", "How far away objects keep their detail.").slider(),
        "tex_lod_scale_global" => row("Texture distance", "How far away textures keep their detail.").slider(),
        "tex_lod_scale_mat_high" => row("High-detail material distance",
            "How far away textures on high-detail materials keep their detail.").slider(),
        "tex_lod_scale_mat_med" => row("Medium-detail material distance",
            "How far away textures on medium-detail materials keep their detail.").slider(),
        "tex_lod_scale_mat_low" => row("Low-detail material distance",
            "How far away textures on low-detail materials keep their detail.").slider(),
        "tex_lod_scale_buildings" => row("Building texture distance",
            "How far away building textures keep their detail.").slider(),
        "tex_lod_scale_objects" => row("Object texture distance",
            "How far away object textures keep their detail.").slider(),
        "tex_lod_scale_hd" => row("Detailed model texture distance",
            "How far away textures on high-detail models keep their detail.").slider(),
        "tex_lod_scale_orphan_hd" => row("Standalone model texture distance",
            "How far away textures keep their detail on high-detail models without a parent model.").slider(),
        "tex_lod_scale_lod" => row("Distant model textures",
            "How far away textures on distant models keep their detail.").slider(),
        "tex_lod_scale_slod1" => row("Far model textures, level 1",
            "How far away textures keep their detail on the first level of far models.").slider(),
        "tex_lod_scale_slod2" => row("Far model textures, level 2",
            "How far away textures keep their detail on the second level of far models.").slider(),
        "tex_lod_scale_slod3" => row("Far model textures, level 3",
            "How far away textures keep their detail on the third level of far models.").slider(),
        "tex_lod_scale_slod4" => row("Far model textures, level 4",
            "How far away textures keep their detail on the fourth level of far models.").slider(),
        "texture_quality" => row("Engine texture quality",
            "No part of the game is known to read this texture quality setting."),
        "texture_streaming_quality" => row("Texture streaming",
            "Quality of texture loading as you move through the world."),
        "max_tex_upgrades_per_frame" => row("Texture upgrades per frame",
            "How many textures can switch to a higher level of detail in one frame."),
        "manual_mip_bias" => row("Texture detail bias",
            "Negative values sharpen textures and positive values soften them.").reverse(),
        "decoration_resolution_shift" => row("Decoration texture resolution",
            "Resolution of decoration textures as a fraction of their full size.").reverse(),
        "small_cull_threshold" => row("Small object cutoff",
            "Objects smaller than this are hidden, so lower values keep more objects visible.").reverse(),
        "imposter_quality" => row("Distant stand-ins", "Quality of the flat images that stand in for distant objects."),
        "sharpen_intensity" => row("Engine sharpening",
            "No part of the game is known to read this extra sharpening strength.").slider(),
    }
    WORLD("World, vehicles and people") {
        "particle_quality" => row("Particles", "Quality of particles such as smoke, sparks and dust."),
        "tree_quality" => row("Trees", "Quality of the trees in the scene."),
        "vehicle_hd_count" => row("High-detail vehicles",
            "How many vehicles can appear in high detail at once.").slider(),
        "vehicle_lod_bias" => row("Vehicle detail bias", "Adjusts the level of detail the game chooses for vehicles."),
        "vehicle_max_texture_quality" => row("Vehicle texture limit", "Highest texture quality allowed for vehicles."),
        "damage_models_enabled" => row("Damage models", "Shows damage to vehicles and objects."),
        "ped_max_texture_quality" => row("Character texture limit", "Highest texture quality allowed for people."),
        "ped_prop_max_texture_quality" => row("Accessory texture limit",
            "Highest texture quality allowed for people's accessories."),
        "weapon_max_texture_quality" => row("Weapon texture limit", "Highest texture quality allowed for weapons."),
        "hair_gpu_memory_budget" => row("Hair memory budget", "How much GPU memory the game sets aside for hair."),
        "hair_simulation_quality" => row("Hair movement", "Quality of the hair simulation."),
        "fur_display_quality" => row("Fur", "Quality of the fur the game draws."),
        "tree_tessellation_enabled" => row("Extra tree geometry",
            "Divides tree surfaces into smaller shapes for finer detail."),
        "tessellation" => row("Surface detail", "How finely the game divides surfaces into smaller shapes."),
        "pom_quality" => row("Surface depth", "Quality of the depth effect that makes flat textures look uneven."),
        "decal_quality" => row("Decals", "Quality of markings applied to surfaces."),
        "deepsurface_quality" => row("Snow, mud and sand",
            "Quality of surfaces that change shape, such as snow, mud and sand."),
        "map_msaa" => row("Smooth map edges", "Uses multiple samples per pixel to smooth edges on the map."),
        "vrs_enabled" => row("Variable-rate shading",
            "Lets the GPU shade different parts of the picture at different levels of detail."),
        "async_compute_enabled" => row("Asynchronous compute",
            "Lets the game send calculations to a separate GPU queue."),
        "transfer_queues_enabled" => row("Transfer queues", "Lets the game use separate queues for data transfers."),
        "desired_fps" => row("Desired frame rate",
            "No part of the game is known to read this second frame rate setting."),
        "graphics_quality_preset" => row("Engine graphics preset",
            "No part of the game is known to read this graphics preset number."),
    }
}

pub(super) fn words(key: &str) -> Words {
    if let Some(e) = entry(key) {
        return e.words;
    }
    match definitions().find(|s| s.key == key) {
        Some(s) => Words { label: s.label, about: s.about },
        None => Words { label: "", about: "" },
    }
}

pub(super) fn choice(key: &str, text: &'static str) -> Cow<'static, str> {
    Cow::Borrowed(match (key, text) {
        ("panel_key", "pageup") => "Page Up",
        ("controller_connection", "usb") => "USB",
        (key, _) if key.starts_with("controller_edge_") => return capital(text).into(),
        ("panel_key", "pagedown") => "Page Down",
        ("panel_key", "scrolllock") => "Scroll Lock",
        ("panel_key", "printscreen") => "Print Screen",
        ("panel_key" | "menu_key" | "first_person_key", name) => {
            let mut label = name.to_owned();
            label[..1].make_ascii_uppercase();
            return label.into();
        }
        ("panel_position", "top-left") => "Top left",
        ("panel_position", "top-right") => "Top right",
        ("panel_position", "bottom-left") => "Bottom left",
        ("panel_position", "bottom-right") => "Bottom right",
        ("upscaler", "off") => "TAAU",
        ("upscaler_sharpening", "1") => "1.0",
        ("texture_detail", "1 level down") => "Half",
        ("texture_detail", "2 levels down") => "Quarter",
        ("decoration_resolution_shift" | "lens_flares_screen_res_div_exponent", shift) => match shift {
            "0" => "Full",
            "1" => "Half",
            "2" => "Quarter",
            "3" => "1/8",
            "4" => "1/16",
            _ => shift,
        },
        ("controller_speaker", "on") => "Controller only",
        ("controller_speaker", "both") => "Controller and main output",
        ("resolution", _) => return text.replace('x', "×").into(),
        ("hdr_peak_brightness" | "hdr_paper_white", _) => return format!("{text} nits").into(),
        ("first_person_fov" | "frame_warp_reach", _) => return format!("{text}°").into(),
        (_, "dlss") => "DLSS",
        (_, "fsr") => "FSR",
        (_, "xess") => "XeSS",
        (_, "xemfg") => "XeSS MFG (experimental)",
        (_, "rcas") => "RCAS",
        (_, "cas") => "CAS",
        (_, "nis") => "NIS",
        (_, "off") => "Off",
        (_, "on") => "On",
        (_, "boost") => "Boost",
        (_, "simple") => "Simple",
        (_, "full") => "Full",
        ("texture_sharpness", "sharp") => "Sharp",
        ("texture_sharpness", "soft") => "Soft",
        (_, "native") => "Native",
        (_, "ultra quality") => "Ultra quality",
        (_, "quality") => "Quality",
        (_, "balanced") => "Balanced",
        (_, "performance") => "Performance",
        (_, "ultra performance") => "Ultra performance",
        (_, "borderless") => "Borderless",
        (_, "windowed") => "Windowed",
        ("neural_rendering_style", "natural") => "Natural",
        ("neural_rendering_style", "standard") => "Standard",
        ("neural_rendering_style", "cinematic") => "Cinematic",
        (_, "linear") => "Linear",
        (_, "quadratic") => "Quadratic",
        (_, "auto") => "Auto",
        (_, "always") => "Always",
        (_, "low") => "Low",
        (_, "medium") => "Medium",
        (_, "high") => "High",
        (_, "ultra") => "Ultra",
        (key, _) if key.starts_with("controller_") => return capital(text).into(),
        _ => text,
    })
}

/// One of the DualSense's options, whose words are its definition's.
fn ours(def: &Setting) -> bool {
    def.page == Page::Controller
}

/// Numbers to slide along, at most one ("off") among them not one.
fn numbers(choices: &[Choice]) -> bool {
    let numbers = choices.iter().filter(|c| c.text.trim_end_matches('%').parse::<f64>().is_ok()).count();
    numbers >= 5 && numbers + 1 >= choices.len()
}

pub(super) fn kind(def: &Setting) -> Kind {
    match def.choices {
        _ if def.key == "resolution" => Kind::Fixed,
        choices if ours(def) && numbers(choices) => Kind::Slider,
        [a, b] if (a.text, b.text) == ("off", "on") => Kind::Switch,
        _ => entry(def.key).map_or(Kind::Stepper, |e| e.kind),
    }
}

pub(super) fn order(def: &Setting) -> Vec<usize> {
    let mut indices: Vec<_> = (0..def.choices.len()).collect();
    // Identifiers follow launcher order, not numeric magnitude.
    if matches!(def.key, "neural_rendering_style" | "panel_key" | "menu_key" | "first_person_key") {
        return indices;
    }
    indices.sort_unstable_by(|&a, &b| def.choices[a].value.total_cmp(&def.choices[b].value));
    if entry(def.key).is_some_and(|e| e.descending) {
        indices.reverse();
    }
    // The game encodes full resolution as zero, before all the fractions.
    if def.key == "scaling_mode" {
        indices.rotate_left(1);
    }
    indices
}

pub(super) fn relevant(key: &str, value: &dyn Fn(&str) -> f64) -> bool {
    entry(key).is_none_or(|e| (e.visible)(value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::controls;

    /// Every setting and control there is.
    fn all() -> Vec<Item> {
        let mut all: Vec<_> = definitions()
            .filter(|s| (!s.at_launch() && !s.ini_only()) || s.key == "resolution")
            .filter(|s| !s.key.starts_with("controller_remap_"))
            .map(|s| Item::Option(s.key))
            .collect();
        all.extend((0..PAD_ACTIONS.len() as u8).chain([RESET_BUTTONS]).map(Item::Pad));
        all.extend([
            Id::AimSensitivity, Id::StickSensitivity, Id::InvertY, Id::SprintMode, Id::KeyboardDriving,
            Id::VehicleAutoCenter, Id::GasRamp, Id::NativeActions, Id::AircraftBumperYaw, Id::AircraftTenkeyless,
            Id::WheelWeaponSwitch, Id::AutoPadLayout,
            Id::PromptStyle, Id::ResetDefaults,
        ].map(Item::Control));
        all.extend((0..mnk::CONTROLS.len()).map(|i| Item::Control(Id::Bind(i))));
        all
    }

    #[test]
    fn every_setting_and_control_appears_once_with_short_distinct_copy() {
        let mut expected = all();
        for tab in Tab::ALL {
            let mut in_tab = std::collections::HashSet::new();
            for group in groups(tab) {
                // Look behind, say, is a row on foot and one in each vehicle.
                let mut in_group = std::collections::HashSet::new();
                for &item in group.items {
                    let at = expected.iter().position(|&i| i == item)
                        .unwrap_or_else(|| panic!("unknown or repeated row {item:?} in {tab:?}"));
                    expected.swap_remove(at);
                    let (label, about) = match item {
                        Item::Option(key) => {
                            let w = words(key);
                            (w.label, w.about)
                        }
                        Item::Control(id) => controls::words(id),
                        Item::Pad(at) => {
                            let w = pad_words(at);
                            (w.label, w.about)
                        }
                    };
                    assert!((1..=34).contains(&label.chars().count()), "{tab:?}: {label}");
                    assert!((1..=200).contains(&about.chars().count()), "{label}: {about}");
                    let first = if matches!(item, Item::Pad(_)) { in_group.insert(label) } else { in_tab.insert(label) };
                    assert!(first, "duplicate {label} in {tab:?}: {}", group.title);
                }
            }
        }
        assert!(expected.is_empty(), "missing rows: {expected:?}");
    }

    /// One of the Controller tab's: what a button presses, or a DualSense
    /// Edge's back button.
    fn buttons(def: &Setting) -> bool {
        def.key.starts_with("controller_remap_") || def.key.starts_with("controller_edge_")
    }

    /// All the DualSense's settings are in the DualSense tab, after the
    /// Controller tab, and only there.
    #[test]
    fn the_dualsense_tab_holds_the_controller_settings() {
        let at = Tab::ALL.iter().position(|&t| t == Tab::DualSense).unwrap();
        assert_eq!(Tab::ALL[at - 1], Tab::Controller);
        let items: Vec<Item> = groups(Tab::DualSense).iter().flat_map(|g| g.items).copied().collect();
        let pads: Vec<&Setting> = definitions().filter(|d| d.page == Page::Controller && !buttons(d)).collect();
        assert_eq!(pads.len(), items.len());
        for def in pads {
            assert!(items.contains(&Item::Option(def.key)), "{}", def.key);
        }
        assert_eq!(groups(Tab::DualSense).iter().map(|g| g.title).collect::<Vec<_>>(), ["Controller", "Sound and light", "Touchpad"]);
    }

    /// What a PS4 controller has too says so, and nothing else does: read from
    /// the code that uses each. It has no adaptive triggers, speaker route or
    /// haptics here.
    #[test]
    fn the_settings_a_ps4_controller_can_use_say_so() {
        for def in definitions().filter(|d| d.page == Page::Controller && !buttons(d)) {
            let there = def.key == "controller_connection"
                || ["controller_light_bar", "controller_touchpad", "controller_swipe_"].iter().any(|start| def.key.starts_with(start));
            assert_eq!(def.about.contains("PS4"), there, "{}: {}", def.key, def.about);
        }
    }

    /// The Controller tab has every action and the Edge's buttons, after the key
    /// bindings: each action once in its set, and every set has some.
    #[test]
    fn the_controller_tab_holds_every_action_and_the_edges_buttons() {
        let at = Tab::ALL.iter().position(|&t| t == Tab::Controller).unwrap();
        assert_eq!(Tab::ALL[at - 1], Tab::KeyBindings);
        let items: Vec<Item> = groups(Tab::Controller).iter().flat_map(|g| g.items).copied().collect();
        let actions: Vec<Item> = items.iter().copied().filter(|i| matches!(i, Item::Pad(at) if *at != RESET_BUTTONS)).collect();
        assert_eq!(actions, (0..PAD_ACTIONS.len() as u8).map(Item::Pad).collect::<Vec<_>>());
        assert_eq!(items.last(), Some(&Item::Pad(RESET_BUTTONS)));
        let (buttons, edge): (Vec<&Setting>, Vec<&Setting>) = definitions()
            .filter(|d| d.page == larp_game::settings::Page::Controller && buttons(d))
            .partition(|d| d.key.starts_with("controller_remap_"));
        assert_eq!(buttons.len(), 16 * Set::ALL.len());
        assert_eq!(edge.len(), 4);
        for def in edge {
            assert!(items.contains(&Item::Option(def.key)), "{}", def.key);
            assert_eq!(kind(def), Kind::Stepper, "{}", def.key);
        }
        for set in Set::ALL {
            assert!(PAD_ACTIONS.iter().any(|a| a.set == Some(set)), "{set:?}");
        }
        for (at, a) in PAD_ACTIONS.iter().enumerate() {
            assert!(a.button < 16);
            let twice = PAD_ACTIONS[..at].iter().any(|b| b.set == a.set && b.button == a.button);
            assert_eq!(twice, a.words.label == "Swim faster", "{}", a.words.label);
        }
        // "Aircraft bumper yaw" moves an aircraft's yaw and fire, nothing else.
        let moved: Vec<_> = PAD_ACTIONS.iter().map(|a| (a, a.with_bumper_yaw()))
            .filter(|(a, b)| a.button != b.button).map(|(a, b)| (a.set, a.words.label, b.button)).collect();
        let fly = Some(Set::Fly);
        assert_eq!(moved, [(fly, "Yaw left", 4), (fly, "Yaw right", 5), (fly, "Fire", 0)]);
        assert_eq!(groups(Tab::Controller).iter().map(|g| g.title).collect::<Vec<_>>(),
            ["On foot", "Combat", "Driving", "Flying", "Boats and swimming", "Phone and menus", "DualSense Edge", "Defaults"]);
        assert_eq!(choice("controller_speaker", "on"), "Controller only");
        assert_eq!(choice("controller_speaker", "both"), "Controller and main output");
        assert_eq!(choice("controller_speaker", "off"), "Off");
        assert_eq!(choice("controller_edge_left_fn", "d-pad up"), "D-pad up");
        assert_eq!(choice("controller_edge_left_fn", "off"), "Off");
    }

    #[test]
    fn controls_match_the_actual_ranges() {
        for def in definitions() {
            if let [off, on] = def.choices && (off.text, on.text) == ("off", "on") {
                assert_eq!(kind(def), Kind::Switch, "{}", def.key);
            } else if def.choices.iter().all(|c| c.text.ends_with('%')) {
                assert_eq!(kind(def), Kind::Slider, "{}", def.key);
            }
        }
        let control = |key: &str| kind(definitions().find(|s| s.key == key).unwrap());
        assert_eq!(control("resolution"), Kind::Fixed);
        assert_eq!(control("rt_directional_shadows"), Kind::Stepper);
        assert_eq!(control("first_person_fov"), Kind::Slider);
        assert_eq!(choice("upscaler", "off"), "TAAU");
        assert_eq!(choice("hdr_paper_white", "150"), "150 nits");
        assert_eq!(choice("first_person_fov", "90"), "90°");
    }

    #[test]
    fn all_choices_are_reachable_and_right_increases_detail() {
        for def in definitions() {
            let mut indices = order(def);
            indices.sort_unstable();
            assert_eq!(indices, (0..def.choices.len()).collect::<Vec<_>>(), "{}", def.key);
        }
        let steps = |key: &str| {
            let def = definitions().find(|s| s.key == key).unwrap();
            order(def).into_iter().map(|i| choice(key, def.choices[i].text)).collect::<Vec<_>>()
        };
        assert_eq!(steps("texture_detail"), ["Quarter", "Half", "Full"]);
        assert_eq!(steps("texture_sharpness"), ["Off", "Soft", "Sharp"]);
        assert_eq!(steps("upscaler_mode"), [
            "Ultra performance", "Performance", "Balanced", "Quality", "Ultra quality", "Native",
        ]);
        assert_eq!(steps("neural_rendering_scale"), ["25%", "50%", "75%", "100%"]);
        assert_eq!(steps("neural_rendering_passes"), ["1x", "2x", "3x"]);
        assert_eq!(steps("neural_rendering_style"), ["Natural", "Standard", "Cinematic"]);
        assert_eq!(steps("neural_rendering_strength"), ["20%", "40%", "60%", "80%", "100%"]);
        assert_eq!(steps("neural_rendering_skin_detail"), ["Auto", "0%", "25%", "50%", "75%", "100%"]);
        assert_eq!(steps("neural_rendering_auto_mask"), ["Off", "On"]);
        assert_eq!(steps("panel_key"), [
            "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F11", "F12", "Insert",
            "Home", "End", "Page Up", "Page Down", "Pause", "Scroll Lock", "Print Screen", "Off",
        ]);
        assert_eq!(steps("perf_alerts"), ["Off", "Auto", "Always"]);
        assert_eq!(steps("display_mode"), ["Windowed", "Borderless"]);
        let scales = steps("scaling_mode");
        assert_eq!(scales[0], "1/2");
        assert_eq!(scales.last().unwrap(), "1/1");
    }

    #[test]
    fn visibility_follows_effective_values() {
        for def in definitions().filter(|d| d.key.starts_with("neural_rendering_")) {
            assert!(!relevant(def.key, &|_| 0.0), "{}", def.key);
            assert!(relevant(def.key, &|key| if key == "neural_rendering" { 1.0 } else { 0.0 }), "{}", def.key);
        }
        for (key, parent, shown_when_on) in [
            ("upscaler_mode", "upscaler", true),
            ("upscaler_sharpening", "upscaler", true),
            ("scaling_mode", "upscaler", false),
            ("frame_generator", "frame_generation", true),
            ("gamma", "hdr", false),
            ("hdr_peak_brightness", "hdr", true),
            ("hdr_brightness", "hdr", true),
            ("hdr_black_level", "hdr", true),
            ("hdr_paper_white", "hdr", true),
            ("first_person_fov", "first_person", true),
            ("motion_blur_limit", "motion_blur", true),
            ("motion_blur_scale", "motion_blur", true),
            ("frame_warp_reach", "frame_warp", true),
        ] {
            for value in [0.0, 1.0] {
                let shown = relevant(key, &|read| {
                    assert_eq!(read, parent, "{key}");
                    value
                });
                assert_eq!(shown, (value > 0.0) == shown_when_on, "{key} with {parent} = {value}");
            }
        }
        // Only DLSS has Ray Reconstruction, so other cards never see it.
        for upscaler in [0.0, 1.0, 2.0, 3.0] {
            for reconstruction in [0.0, 1.0] {
                let shown = relevant("raw_reflections", &|key| match key {
                    "upscaler" => upscaler,
                    "ray_reconstruction" => reconstruction,
                    _ => panic!("unexpected dependency {key}"),
                });
                assert_eq!(shown, upscaler == 1.0 && reconstruction == 1.0);
            }
        }
        for upscaler in [0.0, 1.0, 2.0, 3.0] {
            for strength in [0.0, 0.1] {
                let shown = relevant("upscaler_sharpener", &|key| match key {
                    "upscaler" => upscaler,
                    "upscaler_sharpening" => strength,
                    _ => panic!("unexpected dependency {key}"),
                });
                assert_eq!(shown, upscaler > 0.0 && strength > 0.0);
            }
        }
    }
}
