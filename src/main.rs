#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, bail};
use eframe::{UserEvent, egui};
use redesk::client::Target;
use redesk::config::{Config, SharedConfig};
use redesk::discovery::{self, Discovery};
use redesk::host::Host;
use redesk::ui::home::{Home, Repaint};
use redesk::ui::viewer::{Keyboard, Viewer};
use redesk::{platform, port, ui};
use winit::application::ApplicationHandler;
use winit::event::{DeviceEvent, DeviceId, StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::window::WindowId;

const HELP: &str = "Redesk: acesso remoto na rede local

  redesk                    abre a janela principal
  redesk --background       abre minimizado
  redesk --host             só permite acesso a este computador, sem janela
  redesk connect <IP>       acessa um aparelho diretamente
  redesk --version          mostra a versão";

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("redesk=info")).init();
    platform::init();
    if let Err(e) = run() {
        eprintln!("redesk: {e:#}");
        platform::notify(&format!("{e:#}"));
        // Dá tempo de a notificação sair antes de encerrar.
        std::thread::sleep(std::time::Duration::from_millis(800));
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--help" | "-h") => println!("{HELP}"),
        Some("--version") => println!("redesk {}", env!("CARGO_PKG_VERSION")),
        Some("connect") => return view(&args[1..]),
        Some("--host") => return host_only(),
        Some("--background") => return home(true),
        // O macOS antigo passa um argumento -psn_… ao abrir pelo Finder.
        Some(other) if !other.starts_with("-psn") => bail!("opção desconhecida: {other}\n\n{HELP}"),
        _ => return home(false),
    }
    Ok(())
}

fn host_only() -> Result<()> {
    let config = SharedConfig::new(Config::load()?);
    let _host = Host::start(config.clone(), port(), || ())?;
    let _discovery = Discovery::start(config.clone(), port(), || (), || ())?;
    log::info!("aguardando conexões na porta {} como {}", port(), config.get().name);
    loop {
        std::thread::park();
    }
}

fn home(minimized: bool) -> Result<()> {
    let config = SharedConfig::new(Config::load()?);
    let repaint = Repaint::default();
    let show = Arc::new(AtomicBool::new(false));

    let on_change = repaint.clone();
    let host = match Host::start(config.clone(), port(), move || on_change.request()) {
        Ok(host) => host,
        // Já está aberto: traz a janela existente para a frente.
        Err(_) if discovery::show_running_instance(port()) => return Ok(()),
        Err(e) => return Err(e),
    };
    let (on_change, on_show, flag) = (repaint.clone(), repaint.clone(), show.clone());
    let discovery = Discovery::start(
        config.clone(),
        port(),
        move || on_change.request(),
        move || {
            flag.store(true, Ordering::SeqCst);
            on_show.request();
        },
    )
    .context("não foi possível iniciar a busca na rede")?;

    // Depois de instalado, o aparelho deve estar sempre visível na rede.
    if platform::is_installed() && config.get().autostart.is_none() {
        let enabled = platform::set_autostart(true).map_err(|e| log::warn!("{e:#}")).is_ok();
        let mut config = config.get();
        config.autostart = Some(enabled);
        let _ = config.save();
    }

    let viewport = egui::ViewportBuilder::default()
        .with_title("Redesk")
        .with_app_id("redesk")
        .with_icon(ui::icon())
        .with_inner_size([720.0, 560.0])
        .with_min_inner_size([560.0, 400.0]);
    let options = eframe::NativeOptions { viewport, ..Default::default() };
    eframe::run_native(
        "Redesk",
        options,
        Box::new(move |cc| {
            ui::apply_style(&cc.egui_ctx);
            repaint.set(&cc.egui_ctx);
            Ok(Box::new(Home::new(config, discovery, host, show, minimized)))
        }),
    )
    .map_err(|e| anyhow::anyhow!("não foi possível abrir a janela: {e}"))
}

fn view(args: &[String]) -> Result<()> {
    let address = args.first().context("informe o IP do aparelho")?;
    let option = |name: &str| args.iter().find_map(|a| a.strip_prefix(name)).map(String::from);
    let target = Target {
        addr: redesk::client::parse_address(address, redesk::DEFAULT_PORT)?,
        name: option("--name=").unwrap_or_else(|| address.clone()),
        id: option("--id="),
    };
    let config = Config::load()?;

    let mut builder = EventLoop::<UserEvent>::with_user_event();
    // Sem o menu padrão, Cmd+Q e Cmd+H chegam ao aparelho remoto.
    #[cfg(target_os = "macos")]
    winit::platform::macos::EventLoopBuilderExtMacOS::with_default_menu(&mut builder, false);
    let event_loop = builder.build()?;

    let viewport = egui::ViewportBuilder::default()
        .with_title(format!("{} · Redesk", target.name))
        .with_app_id("redesk")
        .with_icon(ui::icon())
        .with_inner_size([1280.0, 800.0])
        .with_min_inner_size([480.0, 320.0])
        .with_fullscreen(config.open_fullscreen);
    let options = eframe::NativeOptions { viewport, ..Default::default() };
    let keyboard = Keyboard::default();
    let app_keyboard = keyboard.clone();
    let app = eframe::create_native(
        "Redesk",
        options,
        Box::new(move |cc| {
            ui::apply_style(&cc.egui_ctx);
            Ok(Box::new(Viewer::new(target, config, app_keyboard)))
        }),
        &event_loop,
    );
    event_loop.run_app(&mut Intercept { app, keyboard })?;
    Ok(())
}

/// Entrega o teclado ao aparelho remoto antes que o egui o interprete.
struct Intercept<A> {
    app: A,
    keyboard: Keyboard,
}

impl<A: ApplicationHandler<UserEvent>> ApplicationHandler<UserEvent> for Intercept<A> {
    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        if !self.keyboard.intercept(&event) {
            self.app.window_event(event_loop, id, event);
        }
    }
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        self.app.resumed(event_loop);
    }
    fn new_events(&mut self, event_loop: &ActiveEventLoop, cause: StartCause) {
        self.app.new_events(event_loop, cause);
    }
    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        self.app.user_event(event_loop, event);
    }
    fn device_event(&mut self, event_loop: &ActiveEventLoop, id: DeviceId, event: DeviceEvent) {
        self.app.device_event(event_loop, id, event);
    }
    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.app.about_to_wait(event_loop);
    }
    fn suspended(&mut self, event_loop: &ActiveEventLoop) {
        self.app.suspended(event_loop);
    }
    fn exiting(&mut self, event_loop: &ActiveEventLoop) {
        self.app.exiting(event_loop);
    }
    fn memory_warning(&mut self, event_loop: &ActiveEventLoop) {
        self.app.memory_warning(event_loop);
    }
}
