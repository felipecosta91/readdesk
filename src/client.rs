//! Lado que controla: abre a sessão e mantém o estado mostrado na janela.

use std::net::{IpAddr, Shutdown, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use crossbeam_channel::Sender;
use rayon::prelude::*;

use crate::capture::decode_patch;
use crate::clipboard::{ClipboardSync, Progress};
use crate::config::Config;
use crate::discovery::{clean_name, is_local};
use crate::outbox::Outbox;
use crate::proto::{MonitorInfo, Msg, PROTO_VERSION};
use crate::secure::{self, Channel, IDLE_TIMEOUT};

const MAX_SIDE: u32 = 16384;

#[derive(Debug, Clone)]
pub struct Target {
    pub addr: SocketAddr,
    pub name: String,
    /// Identidade anunciada na descoberta; `None` ao digitar um IP.
    pub id: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    Connecting,
    PasswordNeeded,
    Active,
    Closed(String),
}

pub struct Tile {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
    pub rgba: Vec<u8>,
}

pub struct State {
    pub status: Status,
    pub name: String,
    pub os: String,
    pub monitors: Vec<MonitorInfo>,
    pub can_control: bool,
    pub screen: (u32, u32),
    /// Recebidos e ainda não desenhados, com o número de atualizações.
    pub tiles: Vec<Tile>,
    pub updates: u32,
    pub progress: Progress,
    pub notice: Option<(String, Instant)>,
    password: Option<Sender<String>>,
}

#[derive(Clone)]
pub struct Client {
    state: Arc<Mutex<State>>,
    out: Arc<Mutex<Option<Outbox>>>,
    stream: Arc<Mutex<Option<TcpStream>>>,
    closed: Arc<AtomicBool>,
    repaint: Arc<dyn Fn() + Send + Sync>,
}

/// Aceita `192.168.0.10`, `192.168.0.10:47110` ou um nome da rede local.
pub fn parse_address(text: &str, default_port: u16) -> Result<SocketAddr> {
    let text = text.trim();
    let addr = if let Ok(addr) = text.parse::<SocketAddr>() {
        addr
    } else if let Ok(ip) = text.parse::<IpAddr>() {
        SocketAddr::new(ip, default_port)
    } else {
        let host = if text.contains(':') { text.to_string() } else { format!("{text}:{default_port}") };
        host.to_socket_addrs()
            .ok()
            .and_then(|mut found| found.find(SocketAddr::is_ipv4))
            .with_context(|| format!("Endereço não encontrado: {text}"))?
    };
    if !is_local(addr.ip()) {
        bail!("O Redesk só conecta a aparelhos da rede local.");
    }
    Ok(addr)
}

impl Client {
    pub fn connect(
        target: Target,
        config: Config,
        view: (u32, u32),
        repaint: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        let client = Self {
            state: Arc::new(Mutex::new(State {
                status: Status::Connecting,
                name: target.name.clone(),
                os: String::new(),
                monitors: Vec::new(),
                can_control: false,
                screen: (0, 0),
                tiles: Vec::new(),
                updates: 0,
                progress: Progress::Idle,
                notice: None,
                password: None,
            })),
            out: Default::default(),
            stream: Default::default(),
            closed: Default::default(),
            repaint: Arc::new(repaint),
        };
        let this = client.clone();
        std::thread::spawn(move || {
            let error = match this.run(&target, &config, view) {
                Ok(()) => "A sessão foi encerrada.".into(),
                Err(e) => friendly(&e),
            };
            *this.out.lock().unwrap() = None;
            this.update(|s| s.status = Status::Closed(error));
        });
        client
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn update(&self, change: impl FnOnce(&mut State)) {
        change(&mut self.state());
        (self.repaint)();
    }

    pub fn send(&self, msg: Msg) {
        if let Some(out) = &*self.out.lock().unwrap() {
            out.send(msg);
        }
    }

    pub fn answer_password(&self, password: String) {
        let mut state = self.state();
        state.status = Status::Connecting;
        if let Some(sender) = state.password.take() {
            let _ = sender.send(password);
        }
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.state().password = None;
        if let Some(stream) = &*self.stream.lock().unwrap() {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    fn run(&self, target: &Target, config: &Config, view: (u32, u32)) -> Result<()> {
        let stream = TcpStream::connect_timeout(&target.addr, Duration::from_secs(6))
            .context("Não foi possível conectar. Confira se o Redesk está aberto no outro aparelho e se o firewall permite.")?;
        *self.stream.lock().unwrap() = Some(stream.try_clone()?);
        if self.closed.load(Ordering::SeqCst) {
            return Ok(());
        }
        let Channel { mut reader, mut writer, remote_id, binding } =
            secure::handshake(stream.try_clone()?, &config.private_key, true)?;
        if target.id.as_ref().is_some_and(|id| *id != remote_id) {
            bail!("Quem respondeu neste endereço não é o aparelho escolhido. Atualize a lista e tente de novo.");
        }
        writer.send(&Msg::Hello {
            proto: PROTO_VERSION,
            name: config.name.clone(),
            os: std::env::consts::OS.into(),
            view,
        })?;

        loop {
            match reader.recv()? {
                Msg::PasswordRequired { salt } => {
                    let (sender, answer) = crossbeam_channel::bounded(1);
                    self.update(|s| {
                        s.password = Some(sender);
                        s.status = Status::PasswordNeeded;
                    });
                    let password = answer
                        .recv_timeout(Duration::from_secs(110))
                        .context("A senha não foi informada a tempo.")?;
                    let key = secure::password_key(&password, &salt)?;
                    writer.send(&Msg::Password { proof: secure::password_proof(&key, &binding) })?;
                }
                Msg::Denied(reason) => bail!("{}", clean_text(&reason)),
                Msg::Welcome { name, os, monitors, can_control } => {
                    self.update(|s| {
                        s.name = clean_name(&name);
                        s.os = os;
                        s.monitors = monitors;
                        s.can_control = can_control;
                        s.status = Status::Active;
                    });
                    break;
                }
                _ => bail!("Resposta inesperada do outro aparelho."),
            }
        }
        reader.set_timeout(IDLE_TIMEOUT)?;

        let out = Outbox::start(writer, stream);
        *self.out.lock().unwrap() = Some(out.clone());
        let this = self.clone();
        let can_control = self.state().can_control;
        let mut clipboard = can_control.then(|| {
            ClipboardSync::start(
                out.clone(),
                config.max_copy_mb * 1024 * 1024,
                true,
                Arc::new(move |p| this.update(|s| s.progress = p)),
            )
        });

        loop {
            let msg = match reader.recv() {
                Ok(msg) => msg,
                Err(_) if self.closed.load(Ordering::SeqCst) => return Ok(()),
                Err(e) => return Err(e).context("A conexão com o outro aparelho caiu."),
            };
            match msg {
                Msg::Screen(update) => {
                    let (w, h) = (update.width, update.height);
                    if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE {
                        bail!("O outro aparelho enviou uma imagem inválida.");
                    }
                    let tiles = update
                        .patches
                        .par_iter()
                        .map(|p| {
                            let (pw, ph, rgba) = decode_patch(&p.jpeg)?;
                            if p.x as usize + pw > w as usize || p.y as usize + ph > h as usize {
                                bail!("O outro aparelho enviou uma imagem inválida.");
                            }
                            Ok(Tile { x: p.x as usize, y: p.y as usize, w: pw, h: ph, rgba })
                        })
                        .collect::<Result<Vec<_>>>()?;
                    self.update(|s| {
                        if s.screen != (w, h) {
                            s.screen = (w, h);
                            s.tiles.clear();
                        }
                        s.tiles.extend(tiles);
                        s.updates += 1;
                    });
                }
                Msg::Notice(text) => {
                    let text = clean_text(&text);
                    self.update(|s| s.notice = Some((text, Instant::now())));
                }
                Msg::Ping => {}
                msg => {
                    if let Some(clipboard) = &mut clipboard {
                        clipboard.handle(msg);
                    }
                }
            }
        }
    }
}

fn clean_text(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).take(300).collect()
}

fn friendly(error: &anyhow::Error) -> String {
    log::info!("sessão: {error:#}");
    if error.downcast_ref::<std::io::Error>().is_some() && error.chain().count() == 1 {
        return "A conexão com o outro aparelho caiu.".into();
    }
    error.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        assert_eq!(parse_address(" 192.168.0.7 ", 47110).unwrap().to_string(), "192.168.0.7:47110");
        assert_eq!(parse_address("10.0.0.7:5000", 47110).unwrap().to_string(), "10.0.0.7:5000");
        assert!(parse_address("8.8.8.8", 47110).is_err());
    }
}
