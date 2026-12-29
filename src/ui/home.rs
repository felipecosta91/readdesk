//! Janela principal: aparelhos na rede, sessões recebidas e ajustes.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use anyhow::Result;
use eframe::egui::{self, RichText};

use crate::client::{Target, parse_address};
use crate::config::SharedConfig;
use crate::discovery::{self, Device, Discovery};
use crate::host::Host;
use crate::platform::{self, Permissions};
use crate::secure::short_id;
use crate::ui::{BAD, GOOD, WARN, os_label, primary_button};

/// Permite que as threads de rede peçam para redesenhar antes de haver janela.
#[derive(Clone, Default)]
pub struct Repaint(Arc<OnceLock<egui::Context>>);

impl Repaint {
    pub fn set(&self, ctx: &egui::Context) {
        let _ = self.0.set(ctx.clone());
    }

    pub fn request(&self) {
        if let Some(ctx) = self.0.get() {
            ctx.request_repaint();
        }
    }
}

pub struct Home {
    config: SharedConfig,
    discovery: Discovery,
    host: Host,
    show: Arc<AtomicBool>,
    start_minimized: bool,
    quitting: bool,
    id: String,
    addresses: Vec<String>,
    permissions: Permissions,
    checked: Option<Instant>,
    address: String,
    error: Option<String>,
    settings: bool,
    name: String,
    password: String,
}

impl Home {
    pub fn new(
        config: SharedConfig,
        discovery: Discovery,
        host: Host,
        show: Arc<AtomicBool>,
        start_minimized: bool,
    ) -> Self {
        let (id, name) = {
            let config = config.get();
            (config.id(), config.name.clone())
        };
        Self {
            config,
            discovery,
            host,
            show,
            start_minimized,
            quitting: false,
            id,
            addresses: Vec::new(),
            permissions: platform::permissions(),
            checked: None,
            address: String::new(),
            error: None,
            settings: false,
            name,
            password: String::new(),
        }
    }

    fn save(&mut self) {
        let saved = self.config.get().save();
        if let Err(e) = saved {
            self.error = Some(format!("Não foi possível salvar os ajustes: {e}"));
        }
        self.discovery.refresh();
    }

    fn connect(&mut self, target: Target) {
        self.error = open_viewer(&target).err().map(|e| format!("Não foi possível abrir a sessão: {e}"));
    }

    fn connect_address(&mut self) {
        match parse_address(&self.address, crate::DEFAULT_PORT) {
            Ok(addr) => self.connect(Target { addr, name: self.address.trim().into(), id: None }),
            Err(e) => self.error = Some(e.to_string()),
        }
    }

    fn header(&mut self, ui: &mut egui::Ui) {
        let (name, protected, allowed) = {
            let config = self.config.get();
            (config.name.clone(), config.password.is_some(), config.allow_access)
        };
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.label(RichText::new("Este computador").small().weak());
                ui.heading(&name);
                let ips = if self.addresses.is_empty() {
                    "sem rede local".into()
                } else {
                    self.addresses.join(", ")
                };
                ui.label(RichText::new(format!("{ips}  ·  ID {}", short_id(&self.id))).weak());
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Sair").on_hover_text("Fecha o Redesk e desativa o acesso remoto").clicked() {
                    self.quitting = true;
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
                let label = if self.settings { "Voltar" } else { "Ajustes" };
                if ui.button(label).clicked() {
                    self.settings = !self.settings;
                }
            });
        });
        let (color, text) = match (allowed, protected) {
            (false, _) => (BAD, "Acesso desativado: ninguém pode ver esta tela."),
            (true, true) => (GOOD, "Acesso liberado na rede local, com senha."),
            (true, false) => (WARN, "Qualquer pessoa nesta rede pode controlar este computador, sem senha."),
        };
        ui.horizontal(|ui| {
            ui.colored_label(color, text);
            if allowed && !protected && !self.settings && ui.link("Definir senha").clicked() {
                self.settings = true;
            }
        });
    }

    fn warnings(&mut self, ui: &mut egui::Ui) {
        if !self.permissions.screen {
            ui.horizontal(|ui| {
                ui.colored_label(WARN, "O macOS ainda não permite mostrar esta tela.");
                if ui.button("Permitir gravação de tela").clicked() {
                    platform::request_screen();
                }
            });
        }
        if !self.permissions.input {
            ui.horizontal(|ui| {
                ui.colored_label(WARN, "O macOS ainda não permite controlar mouse e teclado.");
                if ui.button("Permitir controle").clicked() {
                    platform::request_input();
                }
            });
        }
        if platform::is_wayland() {
            ui.colored_label(
                WARN,
                "Sessão Wayland: o sistema pode pedir autorização para mostrar e controlar esta tela.",
            );
        }
        if let Some(error) = self.error.clone() {
            ui.horizontal(|ui| {
                ui.colored_label(BAD, error);
                if ui.small_button("Fechar").clicked() {
                    self.error = None;
                }
            });
        }
    }

    fn incoming(&mut self, ui: &mut egui::Ui) {
        for session in self.host.sessions() {
            egui::Frame::group(ui.style()).stroke((1.0, BAD)).show(ui, |ui| {
                ui.horizontal(|ui| {
                    let minutes = session.since.elapsed().as_secs() / 60;
                    ui.label(
                        RichText::new(format!(
                            "{} ({}) está acessando este computador há {minutes} min",
                            session.name,
                            session.addr.ip()
                        ))
                        .strong(),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Desconectar").clicked() {
                            self.host.disconnect(session.key);
                        }
                    });
                });
            });
        }
    }

    fn devices(&mut self, ui: &mut egui::Ui) {
        let devices = self.discovery.devices();
        ui.horizontal(|ui| {
            ui.label(RichText::new("Aparelhos na rede").strong().size(16.0));
            ui.label(RichText::new(devices.len().to_string()).weak());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Procurar agora").clicked() {
                    self.discovery.refresh();
                }
            });
        });
        if devices.is_empty() {
            ui.add_space(24.0);
            ui.vertical_centered(|ui| {
                ui.spinner();
                ui.label("Procurando aparelhos na rede…");
                ui.label(
                    RichText::new("Abra o Redesk no outro computador, na mesma rede. Ele aparece aqui sozinho.").weak(),
                );
            });
            return;
        }
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            for device in devices {
                self.device_row(ui, &device);
            }
        });
    }

    fn device_row(&mut self, ui: &mut egui::Ui, device: &Device) {
        egui::Frame::group(ui.style()).inner_margin(12).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(RichText::new(&device.name).strong().size(15.0));
                    let mut detail =
                        format!("{}  ·  {}  ·  ID {}", os_label(&device.os), device.addr.ip(), short_id(&device.id));
                    if device.password {
                        detail.push_str("  ·  pede senha");
                    }
                    ui.label(RichText::new(detail).weak());
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if !device.available {
                        ui.label(RichText::new("Acesso desativado").weak());
                    } else if ui.add(primary_button("Acessar")).clicked() {
                        self.connect(Target {
                            addr: device.addr,
                            name: device.name.clone(),
                            id: Some(device.id.clone()),
                        });
                    }
                });
            });
        });
    }

    fn settings(&mut self, ui: &mut egui::Ui) {
        let mut changed = false;
        ui.label(RichText::new("Ajustes").strong().size(16.0));

        ui.horizontal(|ui| {
            ui.label("Nome na rede");
            ui.add(egui::TextEdit::singleline(&mut self.name).char_limit(64).desired_width(220.0));
            let differs = self.name.trim() != self.config.get().name;
            if ui.add_enabled(differs && !self.name.trim().is_empty(), egui::Button::new("Salvar")).clicked() {
                self.config.get().name = self.name.trim().into();
                changed = true;
            }
        });

        let protected = self.config.get().password.is_some();
        ui.horizontal(|ui| {
            ui.label("Senha de acesso");
            ui.add(
                egui::TextEdit::singleline(&mut self.password)
                    .password(true)
                    .desired_width(180.0)
                    .hint_text(if protected { "senha definida" } else { "sem senha" }),
            );
            let label = if protected { "Trocar" } else { "Definir" };
            if ui.add_enabled(!self.password.is_empty(), egui::Button::new(label)).clicked() {
                let password = std::mem::take(&mut self.password);
                let result = self.config.get().set_password(&password);
                match result {
                    Ok(()) => changed = true,
                    Err(e) => self.error = Some(e.to_string()),
                }
            }
            if protected && ui.button("Remover").clicked() {
                self.config.get().password = None;
                changed = true;
            }
        });

        let mut options = self.config.get().clone();
        if ui.checkbox(&mut options.allow_access, "Permitir acesso a este computador").changed() {
            self.config.get().allow_access = options.allow_access;
            if !options.allow_access {
                self.host.disconnect_all();
            }
            changed = true;
        }
        if ui
            .checkbox(&mut options.view_only, "Quem acessa só vê a tela, sem controlar")
            .on_hover_text("Vale para as próximas sessões")
            .changed()
        {
            self.config.get().view_only = options.view_only;
            changed = true;
        }
        if ui.checkbox(&mut options.open_fullscreen, "Abrir sessões em tela cheia").changed() {
            self.config.get().open_fullscreen = options.open_fullscreen;
            changed = true;
        }
        let mut autostart = options.autostart.unwrap_or(false);
        if ui.checkbox(&mut autostart, "Iniciar junto com o sistema").changed() {
            match platform::set_autostart(autostart) {
                Ok(()) => {
                    self.config.get().autostart = Some(autostart);
                    changed = true;
                }
                Err(e) => self.error = Some(format!("{e:#}")),
            }
        }
        ui.add_space(8.0);
        ui.label(
            RichText::new(
                "Fechar a janela só minimiza o Redesk; o acesso continua ativo. Para encerrar, use Sair.",
            )
            .weak(),
        );
        if changed {
            self.save();
        }
    }
}

impl eframe::App for Home {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if std::mem::take(&mut self.start_minimized) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        }
        if self.show.swap(false, Ordering::SeqCst) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        if ctx.input(|i| i.viewport().close_requested()) && !self.quitting {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if self.checked.is_none_or(|t| t.elapsed() > Duration::from_secs(2)) {
            self.checked = Some(Instant::now());
            self.permissions = platform::permissions();
            self.addresses = discovery::local_addresses().iter().map(|a| a.ip.to_string()).collect();
        }
        egui::Panel::top("header").show(ui, |ui| {
            ui.add_space(10.0);
            self.header(ui);
            self.warnings(ui);
            self.incoming(ui);
            ui.add_space(8.0);
        });
        if !self.settings {
            egui::Panel::bottom("manual").show(ui, |ui| {
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.label("Conectar por IP");
                    let field = ui.add(
                        egui::TextEdit::singleline(&mut self.address).hint_text("192.168.0.10").desired_width(180.0),
                    );
                    let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    let clicked =
                        ui.add_enabled(!self.address.trim().is_empty(), egui::Button::new("Conectar")).clicked();
                    if clicked || (enter && !self.address.trim().is_empty()) {
                        self.connect_address();
                    }
                });
                ui.add_space(8.0);
            });
        }
        egui::CentralPanel::default().show(ui, |ui| {
            if self.settings { self.settings(ui) } else { self.devices(ui) }
        });
        ui.ctx().request_repaint_after(Duration::from_secs(2));
    }

    fn on_exit(&mut self) {
        self.discovery.leave();
        self.host.disconnect_all();
    }
}

/// Cada sessão é um processo próprio: várias ao mesmo tempo, sem uma derrubar a outra.
fn open_viewer(target: &Target) -> Result<()> {
    let mut command = std::process::Command::new(std::env::current_exe()?);
    command.arg("connect").arg(target.addr.to_string()).arg(format!("--name={}", target.name));
    if let Some(id) = &target.id {
        command.arg(format!("--id={id}"));
    }
    let mut child = command.spawn()?;
    std::thread::spawn(move || child.wait());
    Ok(())
}
