//! Filtros de vídeo de alto rendimiento para el compositor Linux:
//! - Chroma Key en espacio YCbCr (similitud, suavizado y supresión de derrame).
//! - Máscaras SDF (esquinas redondeadas y círculo) + borde de `Source.effects`.
//!
//! Diseñado para coste cero por píxel cuando no hay filtros activos (`is_identity`).

use crate::config::{ChromaKey, Effects, Mask};

/// Parámetros precalculados de una fuente para el bucle de blitting (cero
/// asignaciones por fotograma).
#[derive(Clone, Copy)]
pub struct PreparedFilters {
    pub mask: Mask,
    pub radius: f32,
    pub border_width: f32,
    pub border_b: u8,
    pub border_g: u8,
    pub border_r: u8,
    pub chroma: Option<PreparedChroma>,
}

#[derive(Clone, Copy)]
pub struct PreparedChroma {
    key_cb: f32,
    key_cr: f32,
    similarity: f32,
    inv_smoothness: f32,
    spill: f32,
}

impl PreparedFilters {
    pub fn from_effects(effects: &Effects, scale: f32) -> Self {
        let chroma = effects.chroma_key.as_ref().map(PreparedChroma::from_config);
        Self {
            mask: effects.mask,
            radius: (effects.radius * scale).max(0.0),
            border_width: (effects.border_width * scale).max(0.0),
            border_b: (effects.border_rgb & 0xFF) as u8,
            border_g: ((effects.border_rgb >> 8) & 0xFF) as u8,
            border_r: ((effects.border_rgb >> 16) & 0xFF) as u8,
            chroma,
        }
    }

    #[inline]
    pub fn is_identity(&self) -> bool {
        self.mask == Mask::None && self.border_width <= 0.01 && self.chroma.is_none()
    }

    /// Evalúa la máscara SDF y el borde en coordenadas locales `(lx, ly)` dentro
    /// del rectángulo `(rw, rh)`. Devuelve `(cobertura 0..255, es_borde)`.
    #[inline]
    pub fn eval_mask(&self, lx: f32, ly: f32, rw: f32, rh: f32) -> (u8, bool) {
        let dist = match self.mask {
            Mask::None => {
                if self.border_width <= 0.01 {
                    return (255, false);
                }
                let d_left = -lx;
                let d_right = lx - rw;
                let d_top = -ly;
                let d_bottom = ly - rh;
                d_left.max(d_right).max(d_top).max(d_bottom)
            }
            Mask::Rounded => {
                let half_w = rw * 0.5;
                let half_h = rh * 0.5;
                let r = self.radius.min(half_w).min(half_h);
                let px = (lx - half_w).abs() - (half_w - r);
                let py = (ly - half_h).abs() - (half_h - r);
                px.max(0.0).hypot(py.max(0.0)) + px.max(py).min(0.0) - r
            }
            Mask::Circle => {
                let half_w = rw * 0.5;
                let half_h = rh * 0.5;
                let r = half_w.min(half_h);
                (lx - half_w).hypot(ly - half_h) - r
            }
        };

        if dist > 0.5 {
            return (0, false);
        }
        let cov = ((0.5 - dist).clamp(0.0, 1.0) * 255.0).round() as u8;
        let is_border = self.border_width > 0.01 && dist > -self.border_width;
        (cov, is_border)
    }
}

impl PreparedChroma {
    fn from_config(cfg: &ChromaKey) -> Self {
        let r = ((cfg.key_rgb >> 16) & 0xFF) as f32 / 255.0;
        let g = ((cfg.key_rgb >> 8) & 0xFF) as f32 / 255.0;
        let b = (cfg.key_rgb & 0xFF) as f32 / 255.0;
        let (key_cb, key_cr) = rgb_to_cbcr(r, g, b);
        let smoothness = cfg.smoothness.max(0.001);
        Self {
            key_cb,
            key_cr,
            similarity: cfg.similarity.clamp(0.001, 1.0),
            inv_smoothness: 1.0 / smoothness,
            spill: cfg.spill.clamp(0.0, 1.0),
        }
    }

    /// Aplica chroma key YCbCr + reducción de derrame (*spill suppression*) a un píxel BGRA.
    #[inline]
    pub fn apply(&self, b: u8, g: u8, r: u8, a: u8) -> (u8, u8, u8, u8) {
        if a == 0 {
            return (b, g, r, 0);
        }
        let rf = r as f32 / 255.0;
        let gf = g as f32 / 255.0;
        let bf = b as f32 / 255.0;
        let (cb, cr) = rgb_to_cbcr(rf, gf, bf);
        let dist = (cb - self.key_cb).hypot(cr - self.key_cr);
        let base_mask = ((dist - self.similarity) * self.inv_smoothness).clamp(0.0, 1.0);
        let out_a = ((a as f32) * base_mask).round() as u8;
        if out_a == 0 {
            return (0, 0, 0, 0);
        }
        if self.spill <= 0.001 {
            return (b, g, r, out_a);
        }
        let spill_factor = ((dist - self.similarity) / (self.spill + 0.001)).clamp(0.0, 1.0);
        if spill_factor >= 1.0 {
            return (b, g, r, out_a);
        }
        // Desatura hacia la luminancia en los bordes con derrame de color clave.
        let luma = 0.2126 * rf + 0.7152 * gf + 0.0722 * bf;
        let mix = |c: f32| ((luma + (c - luma) * spill_factor).clamp(0.0, 1.0) * 255.0).round() as u8;
        (mix(bf), mix(gf), mix(rf), out_a)
    }
}

#[inline]
fn rgb_to_cbcr(r: f32, g: f32, b: f32) -> (f32, f32) {
    let cb = -0.168736 * r - 0.331264 * g + 0.5 * b;
    let cr = 0.5 * r - 0.418688 * g - 0.081312 * b;
    (cb, cr)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chroma_key_removes_green_and_preserves_skin_tones() {
        let cfg = ChromaKey::default();
        let chroma = PreparedChroma::from_config(&cfg);
        // Verde croma puro (#00FF00) -> transparente.
        let (_, _, _, a_green) = chroma.apply(0, 255, 0, 255);
        assert_eq!(a_green, 0);
        // Tono piel/cálido -> opaco.
        let (_, _, _, a_skin) = chroma.apply(120, 160, 220, 255);
        assert_eq!(a_skin, 255);
    }

    #[test]
    fn circle_mask_clips_corners_and_keeps_center() {
        let effects = Effects { mask: Mask::Circle, ..Effects::default() };
        let f = PreparedFilters::from_effects(&effects, 1.0);
        let (center_cov, _) = f.eval_mask(50.0, 50.0, 100.0, 100.0);
        let (corner_cov, _) = f.eval_mask(1.0, 1.0, 100.0, 100.0);
        assert_eq!(center_cov, 255);
        assert_eq!(corner_cov, 0);
    }
}
