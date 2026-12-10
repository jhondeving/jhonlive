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
    use super::{apply_theme, bind_keys, main_view};
    use crate::config::Config;
    use gpui_kit::{AppContext as _, TestAppContext, WindowOptions};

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
}

use crate::config::{Config, Platform};
#[cfg(target_os = "macos")]
use crate::i18n::tr;
use gpui_kit::component::{Icon, Sizable as _, Theme, ThemeMode, TitleBar};
use gpui_kit::*;
use std::borrow::Cow;

actions!(
    midulive,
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
pub mod palette {
    use gpui_kit::{Hsla, rgb};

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
        rgb(0x121216).into()
    }
    #[allow(dead_code)]
    pub fn panel_header() -> Hsla {
        rgb(0x16161B).into()
    }
    pub fn row_hover() -> Hsla {
        rgb(0x1A1920).into()
    }
    pub fn row_selected() -> Hsla {
        rgb(0x262115).into()
    }
    pub fn stage() -> Hsla {
        rgb(0x070709).into()
    }
    pub fn accent() -> Hsla {
        rgb(0xD4AF37).into()
    }
}

fn apply_theme(cx: &mut App) {
    #[cfg(target_os = "linux")]
    let ui_font: SharedString = {
        let available = cx.text_system().all_font_names();
        ["Noto Sans", "Inter", "Cantarell", "Ubuntu", "DejaVu Sans", "Liberation Sans"]
            .into_iter()
            .find(|name| available.iter().any(|font| font == name))
            .unwrap_or("sans-serif")
            .into()
    };
    Theme::change(ThemeMode::Dark, None, cx);
    Theme::update(cx, |t| {
        #[cfg(target_os = "linux")]
        {
            t.font_family = ui_font;
        }
        t.background = rgb(0x0B0B0E).into();
        t.foreground = rgb(0xF3EFE6).into();
        t.border = rgb(0x24221F).into();
        t.input = rgb(0x262421).into();
        t.muted = rgb(0x18181E).into();
        t.muted_foreground = rgb(0x9A9486).into();
        t.primary = palette::accent();
        t.primary_hover = rgb(0xE4C35A).into();
        t.primary_active = rgb(0xB89225).into();
        t.primary_foreground = rgb(0x0B0B0E).into();
        t.ring = palette::accent();
        t.button_primary = palette::accent();
        t.button_primary_hover = rgb(0xE4C35A).into();
        t.button_primary_active = rgb(0xB89225).into();
        t.button_primary_foreground = rgb(0x0B0B0E).into();
        t.button_danger = palette::live();
        t.button_danger_hover = rgb(0xF25C68).into();
        t.button_danger_active = rgb(0xCC3340).into();
        t.button_danger_foreground = rgb(0xFFFFFF).into();
        t.secondary = rgb(0x1B1B22).into();
        t.secondary_hover = rgb(0x23232C).into();
        t.secondary_active = rgb(0x2A2A35).into();
        t.popover = rgb(0x15151A).into();
        t.title_bar = rgb(0x0E0E12).into();
        t.title_bar_border = rgb(0x24221F).into();
        t.danger = palette::live();
        t.danger_hover = rgb(0xF25C68).into();
        t.danger_active = rgb(0xCC3340).into();
        t.slider_bar = palette::accent();
        t.radius = px(8.);
        t.radius_lg = px(12.);
        t.font_size = px(13.);
    });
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
        KeyBinding::new("backspace", DeleteSelected, Some("Midulive")),
        KeyBinding::new("delete", DeleteSelected, Some("Midulive")),
        KeyBinding::new("left", NudgeLeft, Some("Midulive")),
        KeyBinding::new("right", NudgeRight, Some("Midulive")),
        KeyBinding::new("up", NudgeUp, Some("Midulive")),
        KeyBinding::new("down", NudgeDown, Some("Midulive")),
        // En el contexto de la ventana principal: dentro de un campo de texto
        // ganan los atajos propios del campo (deshacer texto, copiar texto).
        bind("secondary-z", Box::new(Undo), Some("Midulive")),
        bind("secondary-shift-z", Box::new(Redo), Some("Midulive")),
        bind("secondary-y", Box::new(Redo), Some("Midulive")),
        bind("secondary-c", Box::new(CopyItem), Some("Midulive")),
        bind("secondary-v", Box::new(PasteItem), Some("Midulive")),
    ]);
}

/// Menús de la app, en el idioma actual (se rehacen al cambiarlo).
pub fn set_menus(cx: &mut App) {
    #[cfg(target_os = "linux")]
    let _ = cx;
    #[cfg(target_os = "macos")]
    cx.set_menus([
        Menu::new("Midulive").items([
            MenuItem::action(tr("Acerca de Midulive", "About Midulive"), ShowAbout),
            MenuItem::separator(),
            MenuItem::action(tr("Ajustes…", "Settings…"), OpenSettings),
            MenuItem::separator(),
            MenuItem::action(tr("Salir de Midulive", "Quit Midulive"), Quit),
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
            apply_theme(cx);
            bind_keys(cx);
            // El idioma del sistema antes de cargar: una configuración nueva crea
            // su escena por defecto con el nombre en ese idioma.
            crate::i18n::apply(crate::i18n::Language::System);
            let config = Config::load();
            crate::i18n::apply(config.ui.language);
            set_menus(cx);
            let bounds = Bounds::centered(None, size(px(1320.), px(860.)), cx);
            let opened = gpui_kit::open_window(
                WindowOptions {
                    #[cfg(target_os = "linux")]
                    app_id: Some("live.midu.Midulive".into()),
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    window_min_size: Some(size(px(1040.), px(640.))),
                    titlebar: Some(TitlebarOptions {
                        title: Some("Midulive".into()),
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
