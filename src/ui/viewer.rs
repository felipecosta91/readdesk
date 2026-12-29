//! Janela de uma sessão: mostra a tela remota e envia mouse e teclado.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, Pos2, Rect, RichText, Vec2};
use winit::event::{ElementState, Ime, WindowEvent};
use winit::keyboard::{KeyCode, PhysicalKey};

use crate::client::{Client, Status, Target};
use crate::clipboard::Progress;
use crate::config::Config;
use crate::keys::{KeyTranslator, Press};
use crate::proto::{Key, MouseButton, Msg};
use crate::ui::{BAD, os_label, primary_button};

/// Teclado capturado antes do egui, que esconderia atalhos como Ctrl+C e Ctrl+V.
#[derive(Clone, Default)]
pub struct Keyboard(Arc<Mutex<KeyboardState>>);

#[derive(Default)]
struct KeyboardState {
    keys: KeyTranslator,
    client: Option<Client>,
    active: bool,
    toggle_fullscreen: bool,
    f11_down: bool,
}

impl Keyboard {
    fn state(&self) -> MutexGuard<'_, KeyboardState> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Verdadeiro se o evento foi para o aparelho remoto e a interface deve ignorá-lo.
    pub fn intercept(&self, event: &WindowEvent) -> bool {
        let mut state = self.state();
        let messages = match event {
            WindowEvent::KeyboardInput { event, is_synthetic, .. } => {
                let down = event.state == ElementState::Pressed;
                if event.physical_key == PhysicalKey::Code(KeyCode::F11) {
                    // F11 é a única tecla reservada: entra e sai da tela cheia.
                    if down && !state.f11_down {
                        state.toggle_fullscreen = true;
                    }
                    state.f11_down = down;
                    return false;
                }
                if !state.active {
                    return false;
                }
                if *is_synthetic && down {
                    return true;
                }
                state.keys.handle(Press::from_winit(event))
            }
            WindowEvent::Ime(Ime::Commit(text)) if state.active => vec![Msg::Text(text.clone())],
            WindowEvent::Focused(false) => {
                let released = state.keys.release_all();
                state.send(released);
                return false;
            }
            _ => return false,
        };
        state.send(messages);
        true
    }

    fn send(&self, messages: Vec<Msg>) {
        self.state().send(messages);
    }
}

impl KeyboardState {
    fn send(&self, messages: Vec<Msg>) {
        if let Some(client) = &self.client {
            messages.into_iter().for_each(|m| client.send(m));
        }
    }
}

pub struct Viewer {
    target: Target,
    config: Config,
    client: Option<Client>,
    keyboard: Keyboard,
    texture: Option<egui::TextureHandle>,
    stretch: bool,
    fullscreen: bool,
    toolbar_until: Instant,
    monitor: usize,
    password: String,
    view: (u32, u32),
    view_wanted: ((u32, u32), Instant),
    mouse: Option<(f32, f32)>,
    buttons: Vec<MouseButton>,
    progress: (Progress, Instant),
}

impl Viewer {
    pub fn new(target: Target, config: Config, keyboard: Keyboard) -> Self {
        Self {
            target,
            fullscreen: config.open_fullscreen,
            config,
            client: None,
            keyboard,
            texture: None,
            stretch: false,
            toolbar_until: Instant::now(),
            monitor: 0,
            password: String::new(),
            view: (0, 0),
            view_wanted: ((0, 0), Instant::now()),
            mouse: None,
            buttons: Vec::new(),
            progress: (Progress::Idle, Instant::now()),
        }
    }

    fn connect(&mut self, ctx: &egui::Context, view: (u32, u32)) -> Client {
        let repaint = ctx.clone();
        let client =
            Client::connect(self.target.clone(), self.config.clone(), view, move || repaint.request_repaint());
        self.view = view;
        self.view_wanted = (view, Instant::now());
        self.texture = None;
        self.monitor = 0;
        self.mouse = None;
        self.buttons.clear();
        self.keyboard.state().client = Some(client.clone());
        self.client = Some(client.clone());
        client
    }

    fn toggle_fullscreen(&mut self, ctx: &egui::Context) {
        self.fullscreen = !self.fullscreen;
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.fullscreen));
        self.toolbar_until = Instant::now() + Duration::from_secs(2);
    }

    /// Passa para a textura o que chegou e avisa que pode vir mais.
    fn update_texture(&mut self, ctx: &egui::Context, client: &Client) {
        let (screen, tiles, updates) = {
            let mut state = client.state();
            (state.screen, std::mem::take(&mut state.tiles), std::mem::take(&mut state.updates))
        };
        if updates == 0 {
            return;
        }
        let size = [screen.0 as usize, screen.1 as usize];
        let options = egui::TextureOptions::LINEAR;
        if self.texture.as_ref().is_none_or(|t| t.resolution() != size) {
            let blank = egui::ColorImage::filled(size, Color32::BLACK);
            self.texture = Some(ctx.load_texture("remote", blank, options));
        }
        if let Some(texture) = &mut self.texture {
            for tile in tiles {
                let image = egui::ColorImage::from_rgba_premultiplied([tile.w, tile.h], &tile.rgba);
                texture.set_partial([tile.x, tile.y], image, options);
            }
        }
        for _ in 0..updates {
            client.send(Msg::ScreenAck);
        }
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, client: &Client) {
        let (name, os, monitors, control) = {
            let state = client.state();
            (state.name.clone(), state.os.clone(), state.monitors.clone(), state.can_control)
        };
        ui.horizontal(|ui| {
            ui.label(RichText::new(&name).strong());
            ui.label(RichText::new(os_label(&os)).weak());
            if !control {
                ui.label(RichText::new("somente visualização").weak());
            }
            ui.separator();
            let label = if self.fullscreen { "Sair da tela cheia (F11)" } else { "Tela cheia (F11)" };
            if ui.button(label).clicked() {
                self.toggle_fullscreen(ui.ctx());
            }
            ui.checkbox(&mut self.stretch, "Esticar")
                .on_hover_text("Preenche toda a janela, mesmo deformando a imagem");
            if monitors.len() > 1 {
                for (i, monitor) in monitors.iter().enumerate() {
                    let text = format!("Tela {}", i + 1);
                    let tip = format!("{} · {}×{}", monitor.name, monitor.width, monitor.height);
                    if ui.selectable_label(self.monitor == i, text).on_hover_text(tip).clicked() {
                        self.monitor = i;
                        client.send(Msg::SelectMonitor(i as u8));
                    }
                }
            }
            if control {
                ui.menu_button("Teclas", |ui| {
                    for (label, keys) in [
                        ("Tecla Windows / Command", &[Key::Super][..]),
                        ("Alt + Tab", &[Key::Alt, Key::Tab][..]),
                        ("Command + Tab", &[Key::Super, Key::Tab][..]),
                        ("Ctrl + Shift + Esc", &[Key::Ctrl, Key::Shift, Key::Escape][..]),
                        ("F11", &[Key::F(11)][..]),
                        ("Print Screen", &[Key::PrintScreen][..]),
                    ] {
                        if ui.button(label).clicked() {
                            keys.iter().for_each(|key| client.send(Msg::Key { key: *key, down: true }));
                            keys.iter().rev().for_each(|key| client.send(Msg::Key { key: *key, down: false }));
                            ui.close();
                        }
                    }
                });
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Desconectar").clicked() {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
        });
    }

    fn screen(&mut self, ui: &mut egui::Ui, client: &Client) {
        let area = ui.max_rect();
        ui.painter().rect_filled(area, 0.0, Color32::BLACK);
        self.track_view(ui, client, area);

        let Some(texture) = &self.texture else {
            ui.scope_builder(egui::UiBuilder::new().max_rect(area), |ui| {
                ui.centered_and_justified(|ui| {
                    ui.label(RichText::new("Aguardando a imagem da tela…").color(Color32::GRAY))
                });
            });
            return;
        };
        let rect = if self.stretch { area } else { fit_rect(texture.resolution_vec2(), area) };
        let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
        ui.painter().image(texture.id(), rect, uv, Color32::WHITE);

        let response = ui.interact(area, ui.scope_id().with("remote"), egui::Sense::click_and_drag());
        if client.state().can_control {
            self.mouse(ui, client, rect, response.contains_pointer());
            // Mantém o teclado do sistema compondo acentos (´ + a = á).
            ui.ctx().output_mut(|o| {
                o.ime = Some(egui::output::IMEOutput {
                    purpose: Default::default(),
                    rect: area,
                    cursor_rect: Rect::from_min_size(area.center_bottom(), Vec2::ZERO),
                    should_interrupt_composition: false,
                })
            });
        }
    }

    /// Informa o tamanho da janela, para o outro lado não mandar pixels à toa.
    fn track_view(&mut self, ui: &egui::Ui, client: &Client, area: Rect) {
        let view = pixels(ui.ctx(), area);
        if view != self.view_wanted.0 {
            self.view_wanted = (view, Instant::now());
        }
        if view != self.view {
            let settle = Duration::from_millis(250);
            if self.view_wanted.1.elapsed() >= settle {
                self.view = view;
                client.send(Msg::View { w: view.0, h: view.1 });
            } else {
                ui.ctx().request_repaint_after(settle);
            }
        }
    }

    fn mouse(&mut self, ui: &egui::Ui, client: &Client, rect: Rect, over: bool) {
        let at = |pos: Pos2| {
            let p = (pos - rect.min) / rect.size().max(Vec2::splat(1.0));
            (p.x.clamp(0.0, 1.0), p.y.clamp(0.0, 1.0))
        };
        let events = ui.input(|i| i.events.clone());
        for event in events {
            match event {
                egui::Event::PointerMoved(pos) if over || !self.buttons.is_empty() => {
                    self.move_mouse(client, at(pos));
                }
                egui::Event::PointerButton { pos, button, pressed, .. } => {
                    let button = match button {
                        egui::PointerButton::Primary => MouseButton::Left,
                        egui::PointerButton::Secondary => MouseButton::Right,
                        egui::PointerButton::Middle => MouseButton::Middle,
                        egui::PointerButton::Extra1 => MouseButton::Back,
                        egui::PointerButton::Extra2 => MouseButton::Forward,
                    };
                    let held = self.buttons.contains(&button);
                    if pressed && over && rect.contains(pos) && !held {
                        self.buttons.push(button);
                    } else if !pressed && held {
                        self.buttons.retain(|b| *b != button);
                    } else {
                        continue;
                    }
                    let modifiers = self.keyboard.state().keys.flush();
                    self.keyboard.send(modifiers);
                    self.move_mouse(client, at(pos));
                    client.send(Msg::MouseButton { button, down: pressed });
                }
                egui::Event::MouseWheel { unit, delta, .. } if over => {
                    let lines = match unit {
                        egui::MouseWheelUnit::Line => delta,
                        egui::MouseWheelUnit::Point => delta / 24.0,
                        egui::MouseWheelUnit::Page => delta * 10.0,
                    };
                    let modifiers = self.keyboard.state().keys.flush();
                    self.keyboard.send(modifiers);
                    client.send(Msg::Scroll { dx: lines.x, dy: lines.y });
                }
                _ => {}
            }
        }
    }

    fn move_mouse(&mut self, client: &Client, at: (f32, f32)) {
        if self.mouse != Some(at) {
            self.mouse = Some(at);
            client.send(Msg::MouseMove { x: at.0, y: at.1 });
        }
    }

    fn overlay(&mut self, ui: &egui::Ui, client: &Client) {
        let (progress, notice) = {
            let state = client.state();
            (state.progress.clone(), state.notice.clone())
        };
        if progress != self.progress.0 {
            self.progress = (progress, Instant::now());
        }
        let recent = self.progress.1.elapsed() < Duration::from_secs(5);
        let percent = |done: u64, total: u64| (done as f32 / total.max(1) as f32).clamp(0.0, 1.0);
        let (text, bar) = match &self.progress.0 {
            Progress::Sending { done, total } => {
                (format!("Enviando arquivos ({})", size(*total)), Some(percent(*done, *total)))
            }
            Progress::Receiving { done, total } => {
                (format!("Recebendo arquivos ({})", size(*total)), Some(percent(*done, *total)))
            }
            Progress::Sent if recent => ("Arquivos prontos para colar no outro aparelho".into(), None),
            Progress::Ready(1) if recent => ("Arquivo pronto para colar aqui".into(), None),
            Progress::Ready(n) if recent => (format!("{n} itens prontos para colar aqui"), None),
            Progress::Failed(e) if recent => (format!("A cópia falhou: {e}"), None),
            _ => (String::new(), None),
        };
        let notice = notice.filter(|n| n.1.elapsed() < Duration::from_secs(12)).map(|n| n.0);
        if text.is_empty() && notice.is_none() {
            return;
        }
        egui::Area::new(egui::Id::unique("overlay"))
            .anchor(egui::Align2::CENTER_BOTTOM, [0.0, -24.0])
            .interactable(false)
            .show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    if let Some(notice) = notice {
                        ui.label(notice);
                    }
                    if !text.is_empty() {
                        ui.label(text);
                    }
                    if let Some(value) = bar {
                        ui.add(egui::ProgressBar::new(value).desired_width(260.0).show_percentage());
                    }
                });
            });
        ui.ctx().request_repaint_after(Duration::from_millis(500));
    }

    fn message(&mut self, ui: &mut egui::Ui, client: &Client, status: &Status) {
        ui.vertical_centered(|ui| {
            ui.add_space((ui.available_height() * 0.35).max(20.0));
            match status {
                Status::Connecting | Status::Active => {
                    ui.spinner();
                    ui.label(format!("Conectando a {}…", self.target.name));
                }
                Status::PasswordNeeded => {
                    ui.heading(&self.target.name);
                    ui.label("Este aparelho pede uma senha.");
                    let field =
                        ui.add(egui::TextEdit::singleline(&mut self.password).password(true).desired_width(220.0));
                    if !field.has_focus() && !field.lost_focus() {
                        field.request_focus();
                    }
                    let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if ui.add(primary_button("Entrar")).clicked() || enter {
                        client.answer_password(std::mem::take(&mut self.password));
                    }
                }
                Status::Closed(reason) => {
                    ui.heading("Sessão encerrada");
                    ui.colored_label(BAD, reason);
                    ui.add_space(8.0);
                    if ui.add(primary_button("Conectar de novo")).clicked() {
                        self.client = None;
                    }
                    if ui.button("Fechar").clicked() {
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                }
            }
        });
    }
}

impl eframe::App for Viewer {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let client = match self.client.clone() {
            Some(client) => client,
            None => self.connect(&ctx, pixels(&ctx, ui.max_rect())),
        };
        if std::mem::take(&mut self.keyboard.state().toggle_fullscreen) {
            self.toggle_fullscreen(&ctx);
        }
        let (status, control, os) = {
            let state = client.state();
            (state.status.clone(), state.can_control, state.os.clone())
        };
        {
            let mut keyboard = self.keyboard.state();
            keyboard.active = status == Status::Active && control;
            keyboard.keys.swap_command = cfg!(target_os = "macos") != (os == "macos");
        }
        if status != Status::Active {
            egui::CentralPanel::default().show(ui, |ui| self.message(ui, &client, &status));
            return;
        }
        self.update_texture(&ctx, &client);

        if !self.fullscreen {
            egui::Panel::top("toolbar").show(ui, |ui| self.toolbar(ui, &client));
        }
        egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| self.screen(ui, &client));

        if self.fullscreen {
            // A barra aparece ao encostar o mouse no meio da borda de cima.
            let full = ctx.content_rect();
            let near = ctx.input(|i| i.pointer.hover_pos()).is_some_and(|p| {
                p.y <= full.top() + 2.0 && (p.x - full.center().x).abs() < full.width() / 6.0
            });
            if near && self.buttons.is_empty() {
                self.toolbar_until = Instant::now() + Duration::from_millis(800);
            }
            if Instant::now() < self.toolbar_until {
                let bar = egui::Area::new(egui::Id::unique("toolbar"))
                    .anchor(egui::Align2::CENTER_TOP, [0.0, 0.0])
                    .order(egui::Order::Foreground)
                    .show(&ctx, |ui| {
                        egui::Frame::popup(ui.style()).show(ui, |ui| {
                            ui.set_width((full.width() * 0.7).min(860.0));
                            self.toolbar(ui, &client);
                        });
                    });
                if bar.response.contains_pointer() || egui::Popup::is_any_open(&ctx) {
                    self.toolbar_until = Instant::now() + Duration::from_millis(800);
                }
                ctx.request_repaint_after(Duration::from_millis(200));
            }
        }
        self.overlay(ui, &client);
    }

    fn on_exit(&mut self) {
        if let Some(client) = &self.client {
            client.close();
        }
    }
}

fn pixels(ctx: &egui::Context, area: Rect) -> (u32, u32) {
    let size = area.size() * ctx.pixels_per_point();
    (size.x.round().max(1.0) as u32, size.y.round().max(1.0) as u32)
}

/// Maior retângulo com a proporção da tela remota que cabe na janela, centralizado.
fn fit_rect(size: Vec2, area: Rect) -> Rect {
    let scale = (area.width() / size.x).min(area.height() / size.y);
    Rect::from_center_size(area.center(), size * scale)
}

fn size(bytes: u64) -> String {
    match bytes {
        0..1_000_000 => format!("{} KB", bytes.div_ceil(1000)),
        1_000_000..1_000_000_000 => format!("{:.1} MB", bytes as f64 / 1e6),
        _ => format!("{:.2} GB", bytes as f64 / 1e9),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_screen_fills_fullscreen_without_distortion() {
        let area = Rect::from_min_size(Pos2::ZERO, Vec2::new(1920.0, 1080.0));
        let same = fit_rect(Vec2::new(1280.0, 720.0), area);
        assert_eq!(same, area);
        let square = fit_rect(Vec2::new(1024.0, 1024.0), area);
        assert_eq!(square.size(), Vec2::new(1080.0, 1080.0));
        assert_eq!(square.center(), area.center());
    }
}
