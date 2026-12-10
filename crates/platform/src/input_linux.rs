//! Botones extra del ratón. En Linux la captura global de botones no está
//! implementada: la UI muestra la función como no disponible.

/// No hace nada: existe para que la UI compile y muestre el aviso.
pub struct MouseButtonHook;

impl MouseButtonHook {
    /// Avisa una vez de que la captura de botones no está disponible.
    pub fn start(_on_press: impl Fn(i64) + Send + 'static) -> Self {
        log::warn!("La captura de botones extra del ratón no está disponible en Linux");
        Self
    }

    pub fn set_buttons(&self, _buttons: impl IntoIterator<Item = i64>) {}

    pub fn set_learning(&self, _on: bool) {}
}

/// Linux no concede el permiso porque no hay captura global de botones.
pub fn has_permission() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hook_is_a_safe_noop() {
        let hook = MouseButtonHook::start(|_| {});
        hook.set_buttons([3, 4, 8]);
        hook.set_learning(true);
        hook.set_learning(false);
    }

    #[test]
    fn permission_is_honest() {
        assert!(!has_permission());
    }
}
