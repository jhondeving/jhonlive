//! Motor de transiciones entre escenas para el compositor Linux:
//! `Cut`, `Fade`, `FadeToBlack`, `Slide` y `Swipe`.

use crate::config::TransitionKind;

/// Aplica la transición in-place sobre `dst` (fotograma entrante) usando `prev`
/// (fotograma saliente) con progreso normalizado `progress` en `[0.0, 1.0]`.
pub fn apply(dst: &mut [u8], prev: &[u8], width: u32, height: u32, kind: TransitionKind, progress: f32) {
    if dst.len() != prev.len() || width == 0 || height == 0 {
        return;
    }
    let t = progress.clamp(0.0, 1.0);
    match kind {
        TransitionKind::Cut => {}
        TransitionKind::Fade => {
            let a = (t * 255.0).round() as u32;
            let inv = 255 - a;
            for (d, &p) in dst.iter_mut().zip(prev.iter()) {
                *d = ((*d as u32 * a + p as u32 * inv) / 255) as u8;
            }
        }
        TransitionKind::FadeToBlack => {
            if t < 0.5 {
                let k = ((1.0 - t * 2.0) * 255.0).round() as u32;
                for (d, p) in dst.chunks_exact_mut(4).zip(prev.chunks_exact(4)) {
                    d[0] = ((p[0] as u32 * k) / 255) as u8;
                    d[1] = ((p[1] as u32 * k) / 255) as u8;
                    d[2] = ((p[2] as u32 * k) / 255) as u8;
                    d[3] = 255;
                }
            } else {
                let k = (((t - 0.5) * 2.0) * 255.0).round() as u32;
                for d in dst.chunks_exact_mut(4) {
                    d[0] = ((d[0] as u32 * k) / 255) as u8;
                    d[1] = ((d[1] as u32 * k) / 255) as u8;
                    d[2] = ((d[2] as u32 * k) / 255) as u8;
                    d[3] = 255;
                }
            }
        }
        TransitionKind::Slide => {
            // Deslizamiento horizontal suave (ease-out cúbico): la escena nueva
            // entra desde la derecha empujando a la saliente hacia la izquierda.
            let eased = ease_out_cubic(t);
            let split = ((eased * width as f32).round() as usize).clamp(0, width as usize);
            let stride = width as usize * 4;
            let mut row_tmp = vec![0u8; stride];
            let incoming_bytes = split * 4;
            let outgoing_bytes = stride - incoming_bytes;
            for y in 0..height as usize {
                let off = y * stride;
                let drow = &mut dst[off..off + stride];
                let prow = &prev[off..off + stride];
                // Parte izquierda: resto de la escena saliente desplazada a la izquierda.
                if outgoing_bytes > 0 {
                    row_tmp[..outgoing_bytes].copy_from_slice(&prow[incoming_bytes..]);
                }
                // Parte derecha: escena entrante entrando desde la derecha.
                if incoming_bytes > 0 {
                    row_tmp[outgoing_bytes..].copy_from_slice(&drow[..incoming_bytes]);
                }
                drow.copy_from_slice(&row_tmp);
            }
        }
        TransitionKind::Swipe => {
            // Barrido limpio de izquierda a derecha revelando la escena entrante.
            let eased = ease_out_cubic(t);
            let split = ((eased * width as f32).round() as usize).clamp(0, width as usize);
            let stride = width as usize * 4;
            let cut = split * 4;
            if cut < stride {
                for y in 0..height as usize {
                    let off = y * stride;
                    dst[off + cut..off + stride].copy_from_slice(&prev[off + cut..off + stride]);
                }
            }
        }
    }
}

#[inline]
fn ease_out_cubic(t: f32) -> f32 {
    let inv = 1.0 - t;
    1.0 - inv * inv * inv
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fade_and_fade_to_black_blend_accurately() {
        let mut next = vec![200u8; 8];
        let prev = vec![0u8; 8];
        apply(&mut next, &prev, 2, 1, TransitionKind::Fade, 0.5);
        assert!(next.iter().all(|&b| (98..=102).contains(&b)));

        let mut mid = vec![200, 200, 200, 255];
        let prev_px = vec![100, 100, 100, 255];
        apply(&mut mid, &prev_px, 1, 1, TransitionKind::FadeToBlack, 0.5);
        assert_eq!(&mid[0..3], &[0, 0, 0]);
        assert_eq!(mid[3], 255);
    }

    #[test]
    fn slide_and_swipe_preserve_scene_boundaries() {
        let prev = [10u8, 10, 10, 255].repeat(4);
        let mut next = [240u8, 240, 240, 255].repeat(4);
        apply(&mut next, &prev, 4, 1, TransitionKind::Swipe, 0.5);
        // Al 50 % con ease_out_cubic (~0.875), los píxeles iniciales ya son de `next`.
        assert_eq!(&next[0..4], &[240, 240, 240, 255]);

        let mut next_slide = [240u8, 240, 240, 255].repeat(4);
        apply(&mut next_slide, &prev, 4, 1, TransitionKind::Slide, 0.0);
        assert_eq!(next_slide, prev);
    }
}
