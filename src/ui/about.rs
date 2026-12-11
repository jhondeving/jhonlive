//! Ventana «Acerca de JhonLive»: versión, atribución GPL-3.0, licencia y enlaces.
//!
//! Cumple los avisos legales que exige la GPL-3.0 (sección 0, «Appropriate Legal Notices»)
//! y la atribución obligatoria de los términos adicionales de `NOTICE.md` (sección 7(b))
//! hacia Midulive de midudev.

use crate::i18n::tr;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, IconName, Sizable as _, StyledExt as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;

const UPSTREAM_REPO: &str = "https://github.com/midudev/midulive";

pub fn open(window: &mut Window, cx: &mut App) {
    if window.has_active_dialog(cx) {
        return;
    }
    window.open_dialog(cx, |dialog, _, cx| dialog.w(px(480.)).child(body(cx)));
}

fn body(cx: &App) -> Div {
    let theme = cx.theme();
    let link = |id: &'static str, label: &'static str, url: String| {
        Button::new(id).xsmall().ghost().icon(IconName::ExternalLink).label(label).on_click(move |_, _, cx| cx.open_url(&url))
    };
    v_flex()
        .gap_3()
        .items_center()
        .text_center()
        .pb_2()
        .child(img("jhonlive/icon.png").size(px(56.)).rounded(px(12.)))
        .child(
            v_flex()
                .items_center()
                .child(div().text_lg().font_semibold().child("JhonLive"))
                .child(
                    div()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child(trf!(
                            "Versión {} · Estudio nativo de emisión para Linux",
                            "Version {} · Native live streaming studio for Linux",
                            env!("CARGO_PKG_VERSION")
                        )),
                ),
        )
        .child(
            div()
                .text_xs()
                .font_medium()
                .child("Based on Midulive by midudev (https://github.com/midudev/midulive)"),
        )
        .child(div().text_xs().text_color(theme.muted_foreground).child(
            "Copyright © 2026 Miguel Ángel Durán (midudev) · JhonLive Linux port & contributors",
        ))
        .child(div().text_xs().text_color(theme.muted_foreground).child(tr(
            "Software libre bajo GNU General Public License v3 (GPL-3.0-only) con los términos adicionales de atribución y marca de NOTICE.md. Se ofrece SIN NINGUNA GARANTÍA.",
            "Free software under GNU General Public License v3 (GPL-3.0-only) with the additional attribution and trademark terms in NOTICE.md. It comes with ABSOLUTELY NO WARRANTY.",
        )))
        .child(
            h_flex()
                .gap_1()
                .flex_wrap()
                .justify_center()
                .child(link("about-upstream", tr("Proyecto base (Midulive)", "Upstream (Midulive)"), UPSTREAM_REPO.into()))
                .child(link("about-license", tr("Licencia GPL-3.0", "GPL-3.0 License"), format!("{UPSTREAM_REPO}/blob/main/LICENSE")))
                .child(link("about-notice", tr("Términos adicionales", "Additional terms"), format!("{UPSTREAM_REPO}/blob/main/NOTICE.md")))
                .child(link(
                    "about-third-party",
                    tr("Licencias de terceros", "Third-party licenses"),
                    format!("{UPSTREAM_REPO}/blob/main/THIRD_PARTY_LICENSES.md"),
                )),
        )
}
