//! Ventana de control del motor de captura de Linux.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
};

use eframe::egui;
use parking_lot::Mutex;
use tokio::sync::oneshot;

use crate::{
    config::{AUDIO_BITRATES, Config, Destination, EncoderKind, Platform},
    linux::{self, CaptureSource, Output, PREVIEW_SIZE},
};

pub fn run() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_app_id("io.jhonlive.JhonLive")
            .with_inner_size([1040.0, 660.0])
            .with_min_inner_size([780.0, 520.0]),
        ..Default::default()
    };
    eframe::run_native("JhonLive", options, Box::new(|_| Ok(Box::new(Window::new()))))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Preview,
    Record,
    Stream,
    StreamAndRecord,
}

impl Action {
    fn label(self) -> &'static str {
        match self {
            Self::Preview => "Vista previa",
            Self::Record => "Grabación",
            Self::Stream => "Emisión",
            Self::StreamAndRecord => "Grabación y emisión",
        }
    }
}

struct Session {
    action: Action,
    stop: Option<oneshot::Sender<()>>,
    result: mpsc::Receiver<anyhow::Result<Option<PathBuf>>>,
}

struct Window {
    config: Config,
    source: CaptureSource,
    file: String,
    server: String,
    key: String,
    destination_name: String,
    destination_id: Option<u64>,
    frames: Arc<Mutex<Option<Vec<u8>>>>,
    texture: Option<egui::TextureHandle>,
    session: Option<Session>,
    status: String,
    error: Option<String>,
    close_after_stop: bool,
}

impl Window {
    fn new() -> Self {
        let config = Config::load();
        Self {
            file: next_recording_path(&config),
            config,
            source: CaptureSource::Any,
            server: String::new(),
            key: String::new(),
            destination_name: String::new(),
            destination_id: None,
            frames: Arc::default(),
            texture: None,
            session: None,
            status: "Listo".into(),
            error: None,
            close_after_stop: false,
        }
    }

    fn start(&mut self, action: Action, ctx: &egui::Context) {
        let output = match action {
            Action::Preview => Ok(Output::Preview),
            Action::Record => linux::record_output(Path::new(self.file.trim())),
            Action::Stream => linux::stream_destination(&self.server, &self.key),
            Action::StreamAndRecord => linux::stream_and_record_output(
                &self.server,
                &self.key,
                Path::new(self.file.trim()),
            ),
        };
        let output = match output {
            Ok(output) => output,
            Err(error) => {
                self.error = Some(format!("{error:#}"));
                return;
            }
        };

        *self.frames.lock() = None;
        self.texture = None;
        self.error = None;
        self.status = "Selecciona qué compartir en el diálogo del escritorio…".into();
        self.config.normalize();
        let config = self.config.clone();
        let source = self.source;
        let frames = self.frames.clone();
        let ctx = ctx.clone();
        let (stop, stop_rx) = oneshot::channel();
        let (finished, result) = mpsc::channel();
        let worker = std::thread::Builder::new().name("jhonlive-capture".into()).spawn(move || {
            let redraw = ctx.clone();
            let preview = Box::new(move |frame| {
                *frames.lock() = Some(frame);
                redraw.request_repaint();
            });
            let result = linux::run_session(&config, output, source, Some(preview), Some(stop_rx));
            let _ = finished.send(result);
            ctx.request_repaint();
        });
        match worker {
            Ok(_) => self.session = Some(Session { action, stop: Some(stop), result }),
            Err(error) => self.error = Some(format!("No se pudo iniciar la captura: {error}")),
        }
    }

    fn stop(&mut self) {
        if let Some(session) = &mut self.session
            && let Some(stop) = session.stop.take()
        {
            let _ = stop.send(());
            self.status = "Cerrando la captura…".into();
        }
    }

    fn shortcut(&mut self, ctx: &egui::Context) {
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        let modifiers = egui::Modifiers { ctrl: true, shift: true, ..Default::default() };
        let action = ctx.input_mut(|input| {
            if input.consume_key(modifiers, egui::Key::R) {
                Some(Action::Record)
            } else if input.consume_key(modifiers, egui::Key::S) {
                Some(Action::Stream)
            } else {
                None
            }
        });
        if let Some(action) = action {
            match &self.session {
                Some(session) if session.action == action => self.stop(),
                None => self.start(action, ctx),
                _ => (),
            }
        }
    }

    fn poll_session(&mut self, ctx: &egui::Context) {
        let Some(session) = &self.session else { return };
        let result = match session.result.try_recv() {
            Ok(result) => Some(result),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(Err(anyhow::anyhow!("el hilo de captura se cerró inesperadamente"))),
        };
        if let Some(result) = result {
            let action = session.action;
            self.session = None;
            *self.frames.lock() = None;
            self.texture = None;
            self.status = "Listo".into();
            match result {
                Ok(Some(path)) => {
                    self.status = match action {
                        Action::StreamAndRecord => {
                            format!("Emisión finalizada; grabación guardada: {}", path.display())
                        }
                        _ => format!("Grabación guardada: {}", path.display()),
                    };
                    self.file = next_recording_path(&self.config);
                }
                Ok(None) => (),
                Err(error) if action == Action::StreamAndRecord => {
                    // El backend conserva el MP4 parcial y lo indica en el error.
                    self.file = next_recording_path(&self.config);
                    if self.close_after_stop {
                        eprintln!("JhonLive: {error:#}");
                    }
                    self.error = Some(format!("{error:#}"));
                }
                Err(error) => {
                    if self.close_after_stop {
                        eprintln!("JhonLive: {error:#}");
                    }
                    self.error = Some(format!("{error:#}"));
                }
            }
            if self.close_after_stop {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            return;
        }

        let frame = self.frames.lock().take();
        if let Some(frame) = frame {
            let image = egui::ColorImage::from_rgba_unmultiplied(PREVIEW_SIZE, &frame);
            if let Some(texture) = &mut self.texture {
                texture.set(image, egui::TextureOptions::LINEAR);
            } else {
                self.texture = Some(ctx.load_texture("captura", image, egui::TextureOptions::LINEAR));
                if session.stop.is_some() {
                    self.status = match session.action {
                        Action::Stream => "Captura activa · publicación RTMP solicitada".into(),
                        Action::StreamAndRecord => {
                            "Captura activa · grabando MP4 y emitiendo por RTMP".into()
                        }
                        action => format!("{} · captura activa", action.label()),
                    };
                }
            }
        }
    }

    fn controls(&mut self, ui: &mut egui::Ui) {
        let active = self.session.is_some();
        ui.add_enabled_ui(!active, |ui| {
            ui.heading("Fuente");
            ui.horizontal_wrapped(|ui| {
                ui.selectable_value(&mut self.source, CaptureSource::Any, "Elegir");
                ui.selectable_value(&mut self.source, CaptureSource::Window, "Ventana");
                ui.selectable_value(&mut self.source, CaptureSource::Monitor, "Pantalla");
            });
            ui.label("El selector del escritorio confirma qué se comparte.");
            if ui.button("Abrir vista previa").clicked() {
                self.start(Action::Preview, ui.ctx());
            }

            ui.separator();
            ui.heading("Grabación");
            ui.add(egui::TextEdit::singleline(&mut self.file).hint_text("Ruta del MP4").desired_width(f32::INFINITY));
            if ui.button("Grabar MP4").clicked() {
                self.start(Action::Record, ui.ctx());
            }

            ui.separator();
            ui.heading("Emisión RTMP");
            egui::ComboBox::from_id_salt("destinations")
                .selected_text("Cargar un destino guardado…")
                .show_ui(ui, |ui| {
                    if ui.selectable_label(self.destination_id.is_none(), "Nuevo destino").clicked() {
                        self.destination_id = None;
                        self.destination_name.clear();
                        self.server.clear();
                        self.key.clear();
                    }
                    for destination in &self.config.destinations {
                        if !destination.server.is_empty() && ui.selectable_label(false, &destination.name).clicked() {
                            self.destination_id = Some(destination.id);
                            self.destination_name.clone_from(&destination.name);
                            self.server.clone_from(&destination.server);
                            self.key.clone_from(&destination.key);
                        }
                    }
                });
            ui.add(egui::TextEdit::singleline(&mut self.destination_name).hint_text("Nombre del destino").desired_width(f32::INFINITY));
            ui.add(egui::TextEdit::singleline(&mut self.server).hint_text("rtmps://servidor/app").desired_width(f32::INFINITY));
            ui.add(egui::TextEdit::singleline(&mut self.key).password(true).hint_text("Clave de emisión").desired_width(f32::INFINITY));
            ui.horizontal_wrapped(|ui| {
                if ui.button("Iniciar emisión").clicked() {
                    self.start(Action::Stream, ui.ctx());
                }
                if ui.button("Grabar y emitir").clicked() {
                    self.start(Action::StreamAndRecord, ui.ctx());
                }
                if ui.button("Guardar destino").clicked() {
                    self.save_destination();
                }
            });

            ui.separator();
            ui.collapsing("Ajustes de vídeo y audio", |ui| self.settings(ui));
        });
    }

    fn settings(&mut self, ui: &mut egui::Ui) {
        egui::Grid::new("capture_settings").show(ui, |ui| {
            ui.label("Resolución");
            ui.horizontal(|ui| {
                ui.add(egui::DragValue::new(&mut self.config.video.width).range(160..=7680));
                ui.label("×");
                ui.add(egui::DragValue::new(&mut self.config.video.height).range(90..=4320));
            });
            ui.end_row();
            ui.label("Fotogramas/s");
            ui.add(egui::DragValue::new(&mut self.config.video.fps).range(1..=120));
            ui.end_row();
            ui.label("Vídeo (kbps)");
            ui.add(egui::DragValue::new(&mut self.config.output.video_bitrate_kbps).range(200..=150_000));
            ui.end_row();
            ui.label("Audio (kbps)");
            egui::ComboBox::from_id_salt("audio_bitrate")
                .selected_text(self.config.output.audio_bitrate_kbps.to_string())
                .show_ui(ui, |ui| {
                    for bitrate in AUDIO_BITRATES {
                        ui.selectable_value(&mut self.config.output.audio_bitrate_kbps, bitrate, bitrate.to_string());
                    }
                });
            ui.end_row();
        });
        let mut software_encoder = self.config.output.encoder == EncoderKind::H264Software;
        if ui.checkbox(&mut software_encoder, "Forzar codificación H.264 por CPU").changed() {
            self.config.output.encoder = if software_encoder {
                EncoderKind::H264Software
            } else {
                EncoderKind::H264Hardware
            };
        }
        ui.checkbox(&mut self.config.audio.mic_enabled, "Micrófono predeterminado");
        ui.checkbox(&mut self.config.audio.mic_muted, "Silenciar micrófono");
        ui.add(egui::Slider::new(&mut self.config.audio.mic_volume, 0.0..=2.0).text("Volumen"));
        ui.checkbox(&mut self.config.audio.system_enabled, "Audio del sistema");
        ui.checkbox(&mut self.config.audio.system_muted, "Silenciar audio del sistema");
        ui.add(egui::Slider::new(&mut self.config.audio.system_volume, 0.0..=2.0).text("Volumen del sistema"));
        if ui.button("Guardar ajustes").clicked() {
            self.config.normalize();
            match self.config.save() {
                Ok(()) => {
                    self.error = None;
                    self.status = "Ajustes guardados".into();
                }
                Err(error) => self.error = Some(format!("No se pudieron guardar los ajustes: {error}")),
            }
        }
    }

    fn save_destination(&mut self) {
        if let Err(error) = linux::stream_destination(&self.server, &self.key) {
            self.error = Some(format!("{error:#}"));
            return;
        }
        let name = self.destination_name.trim();
        if name.is_empty() {
            self.error = Some("Escribe un nombre para guardar el destino.".into());
            return;
        }
        let mut config = self.config.clone();
        let id = if let Some(destination) = config.destinations.iter_mut().find(|destination| Some(destination.id) == self.destination_id) {
            destination.name = name.into();
            destination.server = self.server.trim().into();
            destination.key = self.key.trim().into();
            destination.id
        } else {
            let mut destination = Destination::new(Platform::Custom);
            destination.name = name.into();
            destination.server = self.server.trim().into();
            destination.key = self.key.trim().into();
            let id = destination.id;
            config.destinations.push(destination);
            id
        };
        config.normalize();
        match config.save() {
            Ok(()) => {
                self.config = config;
                self.destination_id = Some(id);
                self.error = None;
                self.status = "Destino guardado".into();
            }
            Err(error) => self.error = Some(format!("No se pudo guardar el destino: {error}")),
        }
    }

    fn preview(&self, ui: &mut egui::Ui) {
        let available = ui.available_size();
        let width = available.x.min(available.y * (16.0 / 9.0));
        let size = egui::vec2(width, width * (9.0 / 16.0));
        let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
        if let Some(texture) = &self.texture {
            let uv = egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0));
            ui.painter().image(texture.id(), rect, uv, egui::Color32::WHITE);
        } else {
            ui.painter().rect_filled(rect, 8.0, egui::Color32::from_rgb(20, 22, 26));
            let caption = if self.session.is_some() { "Esperando vídeo…" } else { "Selecciona una fuente para verla aquí" };
            ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, caption, egui::FontId::proportional(16.0), egui::Color32::LIGHT_GRAY);
        }
    }
}

impl eframe::App for Window {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll_session(&ctx);
        if self.session.is_some() && ctx.input(|input| input.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.close_after_stop = true;
            self.stop();
        } else {
            self.shortcut(&ctx);
        }
        egui::Panel::right("controls").default_size(310.0).min_size(280.0).show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| self.controls(ui));
        });
        egui::CentralPanel::default().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading("JhonLive");
                let can_stop = self.session.as_ref().is_some_and(|session| session.stop.is_some());
                if ui.add_enabled(can_stop, egui::Button::new("Detener")).clicked() {
                    self.stop();
                }
            });
            ui.label(&self.status);
            if let Some(error) = &self.error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            ui.separator();
            self.preview(ui);
        });
    }
}

fn next_recording_path(config: &Config) -> String {
    let time = chrono::Local::now().format("%Y%m%d-%H%M%S-%3f");
    Path::new(&config.output.record_dir).join(format!("JhonLive-{time}.mp4")).to_string_lossy().into_owned()
}
