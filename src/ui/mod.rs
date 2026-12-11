//! Interfaz GPUI: arranque de la app, tema, recursos y utilidades compartidas.

mod about;
mod clipboard;
mod dialogs;
#[cfg(target_os = "macos")]
mod gpu;
mod history;
mod main_view;
mod measured;
mod meters;
mod settings;
mod chat;
mod live_panel;
mod twitch;
mod youtube;
#[cfg(all(test, target_os = "macos"))]
mod mouse_tests;
#[cfg(all(test, target_os = "macos"))]
mod ui_tests;

#[cfg(all(test, target_os = "linux"))]
mod linux_ui_tests {
    use super::{apply_theme, bind_keys, dialogs, main_view};
    use crate::config::{Canvas, Config};
    use gpui_kit::{AppContext as _, TestAppContext, WindowOptions};

    fn open_studio(cx: &mut TestAppContext, mut config: Config) -> (gpui_kit::AnyWindowHandle, gpui_kit::Entity<main_view::Shell>) {
        let dir = std::env::temp_dir().join(format!("jhonlive-ui-test-{}", std::process::id()));
        crate::config::use_test_dir(dir);
        config.audio.mic_enabled = false;
        config.audio.system_enabled = false;
        cx.update(|cx| {
            gpui_kit::init(cx);
            apply_theme(cx);
            bind_keys(cx);
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| main_view::Shell::new(config, window, cx))
            })
        }).expect("abrir el estudio")
    }

    #[gpui_kit::test]
    fn studio_rail_keeps_canvas_controls_and_dock_inside_the_window(cx: &mut TestAppContext) {
        let mut config = Config::default();
        config.vertical.enabled = true;
        config.ui.dock_columns = vec![330., 260., 440., 310., 300.];
        let (handle, shell) = open_studio(cx, config);
        let main = shell.read_with(cx, |shell, _| shell.main().clone());
        let mut cx = gpui_kit::VisualTestContext::from_window(handle, cx);
        cx.update(|window, _| window.resize(gpui_kit::size(gpui_kit::px(1040.), gpui_kit::px(640.))));
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.refresh();
            let _ = window.draw(cx);
        });
        let rail = cx.debug_bounds("studio-rail").expect("barra lateral");
        assert_eq!(rail.origin.y, gpui_kit::px(0.), "sin franja sobre la barra lateral");
        let horizontal = cx.debug_bounds("canvas-main").expect("botón horizontal");
        let vertical = cx.debug_bounds("canvas-vertical").expect("botón vertical");
        let scenes = cx.debug_bounds("panel-Escenas").expect("panel de escenas");
        let controls = cx.debug_bounds("panel-Controles").expect("panel de controles");
        let status = cx.debug_bounds("status-bar").expect("barra de estado");
        let video = shell.read_with(&cx, |shell, cx| shell.preview_canvas_rect(Canvas::Main, cx)).unwrap();
        let cards = ["panel-Escenas", "panel-Fuentes", "panel-Mezclador de audio", "panel-Destinos", "panel-Controles"]
            .map(|id| cx.debug_bounds(id).expect(id));
        for pair in cards.windows(2) {
            assert!(pair[1].origin.x - pair[0].right() >= gpui_kit::px(8.), "separación entre tarjetas");
        }
        assert!(status.origin.y - controls.bottom() >= gpui_kit::px(8.), "margen bajo las tarjetas");
        assert!(horizontal.bottom() <= vertical.origin.y, "controles en una columna");
        assert!(horizontal.right() < video.origin.x && horizontal.right() < scenes.origin.x);
        assert!(status.origin.x < horizontal.origin.x && status.right() >= controls.right());
        assert!(video.bottom() <= scenes.origin.y && controls.bottom() <= status.origin.y);

        cx.simulate_click(horizontal.center(), gpui_kit::Modifiers::default());
        cx.run_until_parked();
        main.read_with(&cx, |m, _| assert_eq!(m.shown_canvases(), [Canvas::Vertical]));
        cx.simulate_click(vertical.center(), gpui_kit::Modifiers::default());
        cx.run_until_parked();
        main.read_with(&cx, |m, _| assert_eq!(m.shown_canvases(), [Canvas::Vertical]));
        cx.simulate_click(horizontal.center(), gpui_kit::Modifiers::default());
        cx.run_until_parked();
        main.read_with(&cx, |m, _| assert_eq!(m.shown_canvases(), Canvas::ALL));
    }

    #[gpui_kit::test]
    fn preview_and_meter_updates_keep_linux_dock_views_cached(cx: &mut TestAppContext) {
        let (handle, shell) = open_studio(cx, Config::default());
        let draw = |cx: &mut TestAppContext| {
            cx.update_window(handle, |_, window, cx| {
                let _ = window.draw(cx);
            }).unwrap();
        };
        draw(cx);
        draw(cx);
        let renders = |cx: &mut TestAppContext| {
            shell.read_with(cx, |shell, cx| (shell.dock_renders(cx), shell.dock_panel_renders(cx)))
        };
        let initial = renders(cx);
        assert!(initial.1.into_iter().all(|n| n > 0));
        let meters = shell.read_with(cx, |shell, _| shell.dock_meters());
        for _ in 0..3 {
            meters.update(cx, |_, cx| cx.notify());
            draw(cx);
            shell.update(cx, |shell, cx| shell.notify_preview(cx));
            draw(cx);
        }
        assert_eq!(renders(cx), initial);
    }

    #[gpui_kit::test]
    fn shared_window_draws_without_opening_the_capture_portal(cx: &mut TestAppContext) {
        let (handle, _) = cx.update(|cx| {
            gpui_kit::init(cx);
            apply_theme(cx);
            bind_keys(cx);
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| main_view::Shell::new(Config::default(), window, cx))
            })
        }).expect("abrir la ventana compartida");
        cx.update_window(handle, |_, window, cx| {
            window.refresh();
            let _ = window.draw(cx);
        }).unwrap();
    }

    #[gpui_kit::test]
    fn random_background_palette_changes_colors_in_one_undo_step(cx: &mut TestAppContext) {
        let (handle, shell) = cx.update(|cx| {
            gpui_kit::init(cx);
            apply_theme(cx);
            bind_keys(cx);
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| main_view::Shell::new(Config::default(), window, cx))
            })
        }).expect("abrir la ventana compartida");
        let main = shell.read_with(cx, |shell, _| shell.main().clone());
        let id = cx.update_window(handle, |_, window, cx| {
            let _ = window.draw(cx);
            main.update(cx, |m, cx| dialogs::add_source(m, dialogs::NewSource::Background, window, cx));
            window.refresh();
            let _ = window.draw(cx);
            main.read(cx).selected.unwrap()
        }).unwrap();
        let mut cx = gpui_kit::VisualTestContext::from_window(handle, cx);
        let read_source = |cx: &gpui_kit::VisualTestContext| main.read_with(cx, |m, _| m.source(id).unwrap());
        let original = read_source(&cx);
        let mut previous = original.clone();
        let mut before_last_click = original.clone();
        for _ in 0..2 {
            let button = cx.debug_bounds("background-random-palette").expect("botón de paleta");
            cx.simulate_click(button.center(), gpui_kit::Modifiers::default());
            cx.run_until_parked();
            cx.update(|window, cx| {
                window.refresh();
                let _ = window.draw(cx);
            });
            let current = read_source(&cx);
            assert_ne!(current.kind, previous.kind);
            assert_eq!(current.rect(), original.rect());
            assert_eq!(current.effects, original.effects);
            let style = current.background.unwrap();
            assert!(style.middle_rgb.is_some());
            let original_style = original.background.unwrap();
            assert_eq!(
                (style.mode, style.center_x, style.center_y, style.radius),
                (original_style.mode, original_style.center_x, original_style.center_y, original_style.radius),
            );
            before_last_click = std::mem::replace(&mut previous, current);
        }
        main.update(&mut cx, |m, cx| {
            m.undo(cx);
            assert_eq!(m.source(id).unwrap(), before_last_click);
            m.undo(cx);
            assert_eq!(m.source(id).unwrap(), original);
        });
    }
}

use crate::config::{Config, Platform, ThemePreset, UiAppearance, UiFont};
#[cfg(target_os = "macos")]
use crate::i18n::tr;
use gpui_kit::component::{Icon, Sizable as _, Theme, ThemeMode, TitleBar};
use gpui_kit::*;
use std::borrow::Cow;

actions!(
    jhonlive,
    [
        Quit, ShowAbout, OpenSettings, ToggleStream, ToggleRecord, SaveReplay, DeleteSelected, NudgeLeft, NudgeRight, NudgeUp, NudgeDown,
        Scene1, Scene2, Scene3, Scene4, Scene5, Scene6, Scene7, Scene8, Scene9, Undo, Redo, CopyItem, PasteItem,
        ToggleChatPanel, ChatZoomIn, ChatZoomOut
    ]
);

/// Iconos propios (SVG estilo Lucide) que complementan el set incluido en gpui-kit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppIcon {
    Monitor,
    Window,
    Camera,
    Image,
    Type,
    Lock,
    Unlock,
    Volume,
    VolumeOff,
    MicOff,
    Radio,
    Record,
    Pencil,
    Layers,
    Timer,
    Play,
    Pause,
    RotateCcw,
    Film,
    MessageSquare,
    MessagesSquare,
    Send,
    LogIn,
    Wrench,
    BadgeCheck,
    MonitorUp,
    Blend,
    Smartphone,
    Megaphone,
    Gift,
    Users,
    Flame,
    Sparkles,
    Star,
}

impl AppIcon {
    fn path(self) -> &'static str {
        match self {
            AppIcon::Monitor => "midulive/monitor.svg",
            AppIcon::Window => "midulive/window.svg",
            AppIcon::Camera => "midulive/camera.svg",
            AppIcon::Image => "midulive/image.svg",
            AppIcon::Type => "midulive/type.svg",
            AppIcon::Lock => "midulive/lock.svg",
            AppIcon::Unlock => "midulive/unlock.svg",
            AppIcon::Volume => "midulive/volume.svg",
            AppIcon::VolumeOff => "midulive/volume-off.svg",
            AppIcon::MicOff => "midulive/mic-off.svg",
            AppIcon::Radio => "midulive/radio.svg",
            AppIcon::Record => "midulive/record.svg",
            AppIcon::Pencil => "midulive/pencil.svg",
            AppIcon::Layers => "midulive/layers.svg",
            AppIcon::Timer => "midulive/timer.svg",
            AppIcon::Play => "midulive/play.svg",
            AppIcon::Pause => "midulive/pause.svg",
            AppIcon::RotateCcw => "midulive/rotate-ccw.svg",
            AppIcon::Film => "midulive/film.svg",
            AppIcon::MessageSquare => "midulive/message-square.svg",
            AppIcon::MessagesSquare => "midulive/messages-square.svg",
            AppIcon::Send => "midulive/send.svg",
            AppIcon::LogIn => "midulive/log-in.svg",
            AppIcon::Wrench => "midulive/wrench.svg",
            AppIcon::BadgeCheck => "midulive/badge-check.svg",
            AppIcon::MonitorUp => "midulive/monitor-up.svg",
            AppIcon::Blend => "midulive/blend.svg",
            AppIcon::Smartphone => "midulive/smartphone.svg",
            AppIcon::Megaphone => "midulive/megaphone.svg",
            AppIcon::Gift => "midulive/gift.svg",
            AppIcon::Users => "midulive/users.svg",
            AppIcon::Flame => "midulive/flame.svg",
            AppIcon::Sparkles => "midulive/sparkles.svg",
            AppIcon::Star => "midulive/star.svg",
        }
    }

    pub fn icon(self) -> Icon {
        Icon::default().path(self.path())
    }
}

macro_rules! embedded_icons {
    ($($name:literal),* $(,)?) => {
        &[$((concat!("midulive/", $name, ".svg"),
            include_bytes!(concat!("../../resources/icons/", $name, ".svg")) as &[u8])),*]
    };
}

const ICONS: &[(&str, &[u8])] = embedded_icons![
    "monitor", "window", "camera", "image", "type", "lock", "unlock", "volume", "volume-off", "mic-off",
    "radio", "record", "pencil", "layers", "timer", "play", "pause", "rotate-ccw",
    "film", "message-square", "messages-square", "send", "log-in", "wrench", "badge-check", "monitor-up", "blend", "smartphone",
    "megaphone", "gift", "users", "flame", "sparkles", "star", "twitch",
];

/// Logos oficiales a color (Simple Icons, CC0). Se pintan con `img()`, que
/// respeta los colores del SVG; `svg()` sólo admite un color.
const PLATFORM_LOGOS: &[(&str, &[u8])] = &[
    ("midulive/platforms/youtube.svg", include_bytes!("../../resources/platforms/youtube.svg")),
    ("midulive/platforms/twitch.svg", include_bytes!("../../resources/platforms/twitch.svg")),
    ("midulive/platforms/kick.svg", include_bytes!("../../resources/platforms/kick.svg")),
    ("midulive/platforms/instagram.svg", include_bytes!("../../resources/platforms/instagram.svg")),
    ("midulive/platforms/tiktok.svg", include_bytes!("../../resources/platforms/tiktok.svg")),
    ("midulive/platforms/x.svg", include_bytes!("../../resources/platforms/x.svg")),
    ("midulive/platforms/facebook.svg", include_bytes!("../../resources/platforms/facebook.svg")),
    ("jhonlive/icon.png", include_bytes!("../../resources/jhonlive.png")),
];

/// Morado de Twitch.
pub const TWITCH_PURPLE: u32 = 0x9146FF;

/// Logo de Twitch de un solo color (el del texto), como los demás iconos: el
/// contorno con los ojos (el logo a color, como máscara, sale macizo).
pub fn twitch_glyph() -> Icon {
    Icon::default().path("midulive/twitch.svg")
}

/// Logo de la plataforma a 18 px. RTMP personalizado usa un icono genérico.
pub fn platform_logo(platform: Platform, muted: Hsla) -> AnyElement {
    platform_logo_sized(platform, 18., muted)
}

pub fn platform_logo_sized(platform: Platform, size: f32, muted: Hsla) -> AnyElement {
    let path = match platform {
        Platform::YouTube => "midulive/platforms/youtube.svg",
        Platform::Twitch => "midulive/platforms/twitch.svg",
        Platform::Kick => "midulive/platforms/kick.svg",
        Platform::Instagram => "midulive/platforms/instagram.svg",
        Platform::TikTok => "midulive/platforms/tiktok.svg",
        Platform::X => "midulive/platforms/x.svg",
        Platform::Facebook => "midulive/platforms/facebook.svg",
        Platform::Custom => {
            return div()
                .flex()
                .flex_none()
                .size(px(size))
                .items_center()
                .justify_center()
                .child(AppIcon::Radio.icon().small().text_color(muted))
                .into_any_element();
        }
    };
    img(path).flex_none().size(px(size)).into_any_element()
}

/// Recursos de gpui-kit más los iconos propios incrustados en el binario.
struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some((_, bytes)) = ICONS.iter().chain(PLATFORM_LOGOS).find(|(name, _)| *name == path) {
            return Ok(Some(Cow::Borrowed(*bytes)));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        gpui_kit::assets::Assets.list(path)
    }
}

/// Colores propios que no forman parte del tema de componentes.
/// Se actualizan al vuelo cuando el usuario cambia la paleta en Ajustes → Apariencia
/// mediante atómicos sin bloqueos (coste nulo en el renderizado).
pub mod palette {
    use gpui_kit::{Hsla, rgb};
    use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

    static PANEL: AtomicU32 = AtomicU32::new(0x121216);
    static ROW_HOVER: AtomicU32 = AtomicU32::new(0x1A1920);
    static ROW_SELECTED: AtomicU32 = AtomicU32::new(0x262115);
    static STAGE: AtomicU32 = AtomicU32::new(0x070709);
    static STAGE_GLOW: AtomicU32 = AtomicU32::new(0x17140D);
    static ACCENT: AtomicU32 = AtomicU32::new(0xD4AF37);

    pub(super) fn set_dynamic(panel: u32, row_hover: u32, row_selected: u32, stage: u32, stage_glow: u32, accent: u32) {
        PANEL.store(panel, Relaxed);
        ROW_HOVER.store(row_hover, Relaxed);
        ROW_SELECTED.store(row_selected, Relaxed);
        STAGE.store(stage, Relaxed);
        STAGE_GLOW.store(stage_glow, Relaxed);
        ACCENT.store(accent, Relaxed);
    }

    pub fn live() -> Hsla {
        rgb(0xE84552).into()
    }
    pub fn ok() -> Hsla {
        rgb(0x34D399).into()
    }
    pub fn warn() -> Hsla {
        rgb(0xF5C451).into()
    }
    pub fn panel() -> Hsla {
        rgb(PANEL.load(Relaxed)).into()
    }
    pub fn row_hover() -> Hsla {
        rgb(ROW_HOVER.load(Relaxed)).into()
    }
    pub fn row_selected() -> Hsla {
        rgb(ROW_SELECTED.load(Relaxed)).into()
    }
    pub fn stage() -> Hsla {
        rgb(STAGE.load(Relaxed)).into()
    }
    pub fn stage_glow() -> Hsla {
        rgb(STAGE_GLOW.load(Relaxed)).into()
    }
    pub fn accent() -> Hsla {
        rgb(ACCENT.load(Relaxed)).into()
    }
}

struct ThemeTokens {
    background: u32,
    foreground: u32,
    border: u32,
    input: u32,
    muted: u32,
    muted_foreground: u32,
    accent: u32,
    accent_hover: u32,
    accent_active: u32,
    accent_foreground: u32,
    secondary: u32,
    secondary_hover: u32,
    secondary_active: u32,
    popover: u32,
    title_bar: u32,
    panel: u32,
    row_hover: u32,
    row_selected: u32,
    stage: u32,
    stage_glow: u32,
}

fn theme_tokens(preset: ThemePreset) -> ThemeTokens {
    match preset {
        ThemePreset::ObsidianGold => ThemeTokens {
            background: 0x0B0B0E,
            foreground: 0xF3EFE6,
            border: 0x24221F,
            input: 0x1D1C1A,
            muted: 0x16161B,
            muted_foreground: 0x9A9486,
            accent: 0xD4AF37,
            accent_hover: 0xE4C35A,
            accent_active: 0xB89225,
            accent_foreground: 0x0B0B0E,
            secondary: 0x1A1A20,
            secondary_hover: 0x23222A,
            secondary_active: 0x2B2A34,
            popover: 0x141419,
            title_bar: 0x0E0E12,
            panel: 0x121216,
            row_hover: 0x1B1A20,
            row_selected: 0x262115,
            stage: 0x070709,
            stage_glow: 0x18140C,
        },
        ThemePreset::MidnightCobalt => ThemeTokens {
            background: 0x090B11,
            foreground: 0xEEF2FF,
            border: 0x1E2538,
            input: 0x161B29,
            muted: 0x121623,
            muted_foreground: 0x8D9BB8,
            accent: 0x5B8CFF,
            accent_hover: 0x7AA3FF,
            accent_active: 0x3D6FE6,
            accent_foreground: 0x070A12,
            secondary: 0x161B29,
            secondary_hover: 0x1E2538,
            secondary_active: 0x273049,
            popover: 0x111521,
            title_bar: 0x0C0F17,
            panel: 0x0F131E,
            row_hover: 0x171D2D,
            row_selected: 0x182542,
            stage: 0x06080D,
            stage_glow: 0x0E172E,
        },
        ThemePreset::StudioEmerald => ThemeTokens {
            background: 0x080C0B,
            foreground: 0xECF7F2,
            border: 0x1B2B25,
            input: 0x131F1B,
            muted: 0x111A17,
            muted_foreground: 0x89A69B,
            accent: 0x34D399,
            accent_hover: 0x52E0AC,
            accent_active: 0x1FB680,
            accent_foreground: 0x06100C,
            secondary: 0x141F1B,
            secondary_hover: 0x1C2B26,
            secondary_active: 0x243730,
            popover: 0x0F1714,
            title_bar: 0x0B100E,
            panel: 0x0E1512,
            row_hover: 0x15221D,
            row_selected: 0x132C24,
            stage: 0x050807,
            stage_glow: 0x0C2019,
        },
        ThemePreset::CrimsonBroadcast => ThemeTokens {
            background: 0x0C090B,
            foreground: 0xF7EEF1,
            border: 0x2B1E24,
            input: 0x1F161B,
            muted: 0x191216,
            muted_foreground: 0xA88E99,
            accent: 0xF43F5E,
            accent_hover: 0xFB617B,
            accent_active: 0xD62947,
            accent_foreground: 0xFFFFFF,
            secondary: 0x1E151A,
            secondary_hover: 0x291D23,
            secondary_active: 0x34242C,
            popover: 0x161013,
            title_bar: 0x100C0E,
            panel: 0x140E11,
            row_hover: 0x21171C,
            row_selected: 0x311721,
            stage: 0x080607,
            stage_glow: 0x200E15,
        },
        ThemePreset::MinimalSlate => ThemeTokens {
            background: 0x0B0C0F,
            foreground: 0xF1F5F9,
            border: 0x22252E,
            input: 0x181A20,
            muted: 0x14161B,
            muted_foreground: 0x949BA8,
            accent: 0xE2E8F0,
            accent_hover: 0xF8FAFC,
            accent_active: 0xCBD5E1,
            accent_foreground: 0x0B0C0F,
            secondary: 0x181A21,
            secondary_hover: 0x21242D,
            secondary_active: 0x2A2E3A,
            popover: 0x13151A,
            title_bar: 0x0E1014,
            panel: 0x111318,
            row_hover: 0x1A1D24,
            row_selected: 0x232732,
            stage: 0x07080A,
            stage_glow: 0x141720,
        },
    }
}

fn resolve_ui_font(font: UiFont, cx: &App) -> SharedString {
    let available = cx.text_system().all_font_names();
    font.candidates()
        .iter()
        .copied()
        .find(|name| available.iter().any(|installed| installed == name))
        .or_else(|| {
            UiFont::System
                .candidates()
                .iter()
                .copied()
                .find(|name| available.iter().any(|installed| installed == name))
        })
        .unwrap_or("sans-serif")
        .into()
}

pub fn apply_appearance(appearance: UiAppearance, cx: &mut App) {
    let tokens = theme_tokens(appearance.theme);
    palette::set_dynamic(
        tokens.panel,
        tokens.row_hover,
        tokens.row_selected,
        tokens.stage,
        tokens.stage_glow,
        tokens.accent,
    );
    let ui_font = resolve_ui_font(appearance.font, cx);
    let font_size = appearance.density.font_size();
    let radius = appearance.density.radius();
    Theme::change(ThemeMode::Dark, None, cx);
    Theme::update(cx, |t| {
        #[cfg(target_os = "linux")]
        {
            t.font_family = ui_font;
        }
        #[cfg(target_os = "macos")]
        if appearance.font != UiFont::System {
            t.font_family = ui_font;
        }
        t.background = rgb(tokens.background).into();
        t.foreground = rgb(tokens.foreground).into();
        t.border = rgb(tokens.border).into();
        t.input = rgb(tokens.input).into();
        t.muted = rgb(tokens.muted).into();
        t.muted_foreground = rgb(tokens.muted_foreground).into();
        t.primary = rgb(tokens.accent).into();
        t.primary_hover = rgb(tokens.accent_hover).into();
        t.primary_active = rgb(tokens.accent_active).into();
        t.primary_foreground = rgb(tokens.accent_foreground).into();
        t.ring = rgb(tokens.accent).into();
        t.button_primary = rgb(tokens.accent).into();
        t.button_primary_hover = rgb(tokens.accent_hover).into();
        t.button_primary_active = rgb(tokens.accent_active).into();
        t.button_primary_foreground = rgb(tokens.accent_foreground).into();
        t.button_danger = palette::live();
        t.button_danger_hover = rgb(0xF25C68).into();
        t.button_danger_active = rgb(0xCC3340).into();
        t.button_danger_foreground = rgb(0xFFFFFF).into();
        t.secondary = rgb(tokens.secondary).into();
        t.secondary_hover = rgb(tokens.secondary_hover).into();
        t.secondary_active = rgb(tokens.secondary_active).into();
        t.popover = rgb(tokens.popover).into();
        t.title_bar = rgb(tokens.title_bar).into();
        t.title_bar_border = rgb(tokens.border).into();
        t.danger = palette::live();
        t.danger_hover = rgb(0xF25C68).into();
        t.danger_active = rgb(0xCC3340).into();
        t.slider_bar = rgb(tokens.accent).into();
        t.radius = px(radius);
        t.radius_lg = px(radius + 4.);
        t.font_size = px(font_size);
    });
}

#[cfg(test)]
fn apply_theme(cx: &mut App) {
    apply_appearance(UiAppearance::default(), cx);
}

fn bind_keys(cx: &mut App) {
    let bind = |keystrokes: &str, action: Box<dyn Action>, context: Option<&str>| {
        let predicate = context.map(|c| KeyBindingContextPredicate::parse(c).unwrap().into());
        KeyBinding::load(keystrokes, action, predicate, false, None, cx).unwrap()
    };
    cx.bind_keys([
        bind("secondary-q", Box::new(Quit), None),
        bind("secondary-,", Box::new(OpenSettings), None),
        bind("secondary-shift-s", Box::new(ToggleStream), None),
        bind("secondary-shift-r", Box::new(ToggleRecord), None),
        bind("secondary-shift-b", Box::new(SaveReplay), None),
        bind("secondary-1", Box::new(Scene1), None),
        bind("secondary-2", Box::new(Scene2), None),
        bind("secondary-3", Box::new(Scene3), None),
        bind("secondary-4", Box::new(Scene4), None),
        bind("secondary-5", Box::new(Scene5), None),
        bind("secondary-6", Box::new(Scene6), None),
        bind("secondary-7", Box::new(Scene7), None),
        bind("secondary-8", Box::new(Scene8), None),
        bind("secondary-9", Box::new(Scene9), None),
        // En teclados donde «+» va con mayúsculas, ⌘= también agranda.
        bind("secondary-+", Box::new(ChatZoomIn), None),
        bind("secondary-=", Box::new(ChatZoomIn), None),
        bind("secondary--", Box::new(ChatZoomOut), None),
        KeyBinding::new("backspace", DeleteSelected, Some("JhonLive")),
        KeyBinding::new("delete", DeleteSelected, Some("JhonLive")),
        KeyBinding::new("left", NudgeLeft, Some("JhonLive")),
        KeyBinding::new("right", NudgeRight, Some("JhonLive")),
        KeyBinding::new("up", NudgeUp, Some("JhonLive")),
        KeyBinding::new("down", NudgeDown, Some("JhonLive")),
        // En el contexto de la ventana principal: dentro de un campo de texto
        // ganan los atajos propios del campo (deshacer texto, copiar texto).
        bind("secondary-z", Box::new(Undo), Some("JhonLive")),
        bind("secondary-shift-z", Box::new(Redo), Some("JhonLive")),
        bind("secondary-y", Box::new(Redo), Some("JhonLive")),
        bind("secondary-c", Box::new(CopyItem), Some("JhonLive")),
        bind("secondary-v", Box::new(PasteItem), Some("JhonLive")),
    ]);
}

/// Menús de la app, en el idioma actual (se rehacen al cambiarlo).
pub fn set_menus(cx: &mut App) {
    #[cfg(target_os = "linux")]
    let _ = cx;
    #[cfg(target_os = "macos")]
    cx.set_menus([
        Menu::new("JhonLive").items([
            MenuItem::action(tr("Acerca de JhonLive", "About JhonLive"), ShowAbout),
            MenuItem::separator(),
            MenuItem::action(tr("Ajustes…", "Settings…"), OpenSettings),
            MenuItem::separator(),
            MenuItem::action(tr("Salir de JhonLive", "Quit JhonLive"), Quit),
        ]),
        Menu::new(tr("Edición", "Edit")).items([
            MenuItem::action(tr("Deshacer", "Undo"), Undo),
            MenuItem::action(tr("Rehacer", "Redo"), Redo),
            MenuItem::separator(),
            MenuItem::action(tr("Copiar escena o fuente", "Copy Scene or Source"), CopyItem),
            MenuItem::action(tr("Pegar", "Paste"), PasteItem),
        ]),
        Menu::new(tr("Emisión", "Stream")).items([
            MenuItem::action(tr("Iniciar / detener transmisión", "Start / Stop Streaming"), ToggleStream),
            MenuItem::action(tr("Iniciar / detener grabación", "Start / Stop Recording"), ToggleRecord),
            MenuItem::separator(),
            MenuItem::action(tr("Mostrar / ocultar panel de chat", "Show / Hide Chat Panel"), ToggleChatPanel),
        ]),
    ]);
}

pub fn run() {
    gpui_kit::application().with_assets(AppAssets).with_quit_mode(QuitMode::LastWindowClosed).run(
        |cx: &mut App| {
            gpui_kit::init(cx);
            bind_keys(cx);
            // El idioma del sistema antes de cargar: una configuración nueva crea
            // su escena por defecto con el nombre en ese idioma.
            crate::i18n::apply(crate::i18n::Language::System);
            let config = Config::load();
            apply_appearance(config.ui.appearance, cx);
            crate::i18n::apply(config.ui.language);
            set_menus(cx);
            let bounds = Bounds::centered(None, size(px(1320.), px(860.)), cx);
            let opened = gpui_kit::open_window(
                WindowOptions {
                    #[cfg(target_os = "linux")]
                    app_id: Some("io.jhonlive.JhonLive".into()),
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    window_min_size: Some(size(px(1040.), px(640.))),
                    titlebar: Some(TitlebarOptions {
                        title: Some("JhonLive".into()),
                        // gpui-component coloca los semáforos para una barra de 34 px (y = 9);
                        // la nuestra es más alta, así que los bajamos para centrarlos.
                        #[cfg(target_os = "macos")]
                        traffic_light_position: Some(point(px(9.), px(9. + (main_view::TOP_HEIGHT - 34.) / 2.))),
                        ..TitleBar::title_bar_options()
                    }),
                    ..TitleBar::window_options()
                },
                cx,
                |window, cx| cx.new(|cx| main_view::Shell::new(config, window, cx)),
            );
            if let Err(error) = opened {
                eprintln!("{}", trf!("No se pudo abrir la ventana: {error:#}", "Could not open the window: {error:#}"));
                cx.quit();
                return;
            }
            cx.activate(true);
        },
    );
}

/// Cifras de ancho fijo (OpenType `tnum`): un contador que cambia no mueve lo
/// que tiene al lado.
pub fn tabular_figures() -> FontFeatures {
    FontFeatures(std::sync::Arc::new(vec![("tnum".into(), 1)]))
}

/// Texto que ocupa al menos el ancho de `template` (más si no cabe), para que
/// la barra de estado no baile cuando cambian las cifras. Con
/// [`tabular_figures`], basta con que la plantilla tenga tantos dígitos como el
/// valor más largo esperado.
pub fn steady(text: impl Into<SharedString>, template: &'static str) -> Div {
    div()
        .flex()
        .flex_col()
        .whitespace_nowrap()
        // Sin alto ni pintura: sólo aporta su ancho.
        .child(div().h_0().overflow_hidden().child(template))
        .child(text.into())
}

/// "01:02:03"
pub fn format_clock(secs: u64) -> String {
    format!("{:02}:{:02}:{:02}", secs / 3600, (secs / 60) % 60, secs % 60)
}

pub fn format_bytes(bytes: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= 1024.0 * MB { format!("{:.2} GB", b / (1024.0 * MB)) } else { format!("{:.1} MB", b / MB) }
}

/// Acepta "#RRGGBB", "RRGGBB" o "#RGB".
pub fn parse_hex_color(text: &str) -> Option<u32> {
    let hex = text.trim().trim_start_matches('#');
    match hex.len() {
        6 => u32::from_str_radix(hex, 16).ok(),
        3 => {
            let v = u32::from_str_radix(hex, 16).ok()?;
            let (r, g, b) = ((v >> 8) & 0xF, (v >> 4) & 0xF, v & 0xF);
            Some((r * 17) << 16 | (g * 17) << 8 | (b * 17))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[core::prelude::v1::test]
    fn formats() {
        assert_eq!(format_clock(3723), "01:02:03");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.0 MB");
        assert_eq!(format_bytes(3 * 1024 * 1024 * 1024), "3.00 GB");
    }

    #[core::prelude::v1::test]
    fn hex_colors() {
        assert_eq!(parse_hex_color("#FF8800"), Some(0xFF8800));
        assert_eq!(parse_hex_color("abc"), Some(0xAABBCC));
        assert_eq!(parse_hex_color(" #0f0 "), Some(0x00FF00));
        assert_eq!(parse_hex_color("#12345"), None);
        assert_eq!(parse_hex_color("zzzzzz"), None);
    }
}
