//! Pantallas activas y su identificador estable.
//!
//! En Linux la captura la decide el portal del escritorio: no hay un
//! identificador numérico de pantalla como `CGDirectDisplayID`. La UI usa esta
//! lista sólo para detectar cambios de pantalla, así que devolver una lista
//! vacía es correcto: el portal sigue ofreciendo monitores y ventanas.

/// Identificadores de las pantallas activas. En Linux no existen.
pub fn active_displays() -> Vec<u32> {
    Vec::new()
}

/// UUID estable de una pantalla. En Linux lo aporta el portal, no CoreGraphics.
pub fn display_uuid(_id: u32) -> String {
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_has_no_coregraphics_displays() {
        assert!(active_displays().is_empty());
        assert!(display_uuid(1).is_empty());
    }
}
