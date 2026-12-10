//! Motor nativo de Linux (PipeWire, V4L2, GStreamer y compositor multi-fuente).
pub(crate) mod browser;
pub mod compositor;
mod core;
pub mod devices;
mod encoders;
mod filters;
mod replay;
mod session;
mod sources;
mod transitions;

pub use core::{DestState, DestStats, Engine, FrameHealth, Stats};

pub mod sys {
    pub type PixelBuffer = std::sync::Arc<gpui_kit::RenderImage>;
}

pub mod enhanced {
    #[allow(dead_code)]
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum EnhancedState {
        Preparing,
        Active { summary: String, warning: Option<String> },
        Fallback(String),
    }
}

// El diagnóstico de Metal tiene su propia vista en macOS.
pub mod gpu {
    #[derive(Clone, Debug)]
    pub struct EncoderStatus {
        pub name: &'static str,
    }
}
