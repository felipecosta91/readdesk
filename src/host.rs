//! Lado controlado: aceita conexões da rede local e atende cada sessão.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::capture::{self, Capture};
use crate::clipboard::ClipboardSync;
use crate::config::SharedConfig;
use crate::discovery::{clean_name, is_local};
use crate::input::Injector;
use crate::outbox::Outbox;
use crate::proto::{Msg, PROTO_VERSION};
use crate::secure::{self, Channel, IDLE_TIMEOUT};
use crate::platform;

const MAX_CONNECTIONS: usize = 16;
const MAX_FAILURES: u32 = 5;
const LOCKOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone)]
pub struct Session {
    pub key: u64,
    pub name: String,
    pub addr: SocketAddr,
    pub since: Instant,
}

#[derive(Clone)]
pub struct Host {
    config: SharedConfig,
    sessions: Arc<Mutex<Vec<(Session, TcpStream)>>>,
    failures: Arc<Mutex<HashMap<IpAddr, (u32, Instant)>>>,
    connections: Arc<AtomicUsize>,
    next_key: Arc<AtomicU64>,
    on_change: Arc<dyn Fn() + Send + Sync>,
}

impl Host {
    pub fn start(config: SharedConfig, port: u16, on_change: impl Fn() + Send + Sync + 'static) -> Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, port))
            .with_context(|| format!("a porta {port} já está em uso"))?;
        let host = Self {
            config,
            sessions: Default::default(),
            failures: Default::default(),
            connections: Default::default(),
            next_key: Default::default(),
            on_change: Arc::new(on_change),
        };
        let this = host.clone();
        std::thread::Builder::new().name("host".into()).spawn(move || {
            loop {
                match listener.accept() {
                    Ok((stream, addr)) => this.accept(stream, addr),
                    Err(e) => {
                        log::warn!("accept: {e}");
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            }
        })?;
        Ok(host)
    }

    pub fn sessions(&self) -> Vec<Session> {
        self.sessions.lock().unwrap().iter().map(|s| s.0.clone()).collect()
    }

    pub fn disconnect(&self, key: u64) {
        for (session, stream) in self.sessions.lock().unwrap().iter() {
            if session.key == key {
                let _ = stream.shutdown(Shutdown::Both);
            }
        }
    }

    pub fn disconnect_all(&self) {
        for (_, stream) in self.sessions.lock().unwrap().iter() {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    fn accept(&self, stream: TcpStream, addr: SocketAddr) {
        // Só a rede local entra, mesmo que o roteador exponha a porta.
        if !is_local(addr.ip()) || self.connections.load(Ordering::SeqCst) >= MAX_CONNECTIONS {
            return;
        }
        self.connections.fetch_add(1, Ordering::SeqCst);
        let this = self.clone();
        std::thread::spawn(move || {
            // Uma falha inesperada em uma sessão não pode ocupar a vaga para sempre.
            struct Slot(Arc<AtomicUsize>);
            impl Drop for Slot {
                fn drop(&mut self) {
                    self.0.fetch_sub(1, Ordering::SeqCst);
                }
            }
            let _slot = Slot(this.connections.clone());
            if let Err(e) = this.serve(stream, addr) {
                log::info!("sessão de {addr} encerrada: {e:#}");
            }
        });
    }

    fn locked_out(&self, ip: IpAddr) -> bool {
        let mut failures = self.failures.lock().unwrap();
        failures.retain(|_, (_, at)| at.elapsed() < LOCKOUT);
        failures.get(&ip).is_some_and(|(n, _)| *n >= MAX_FAILURES)
    }

    fn serve(&self, stream: TcpStream, addr: SocketAddr) -> Result<()> {
        let private = self.config.get().private_key.clone();
        let Channel { mut reader, mut writer, binding, .. } =
            secure::handshake(stream.try_clone()?, &private, false)?;
        let Msg::Hello { proto, name, view, .. } = reader.recv_limited(4096)? else {
            bail!("abertura inesperada");
        };
        let name = clean_name(&name);
        let mut deny = |reason: &str| -> Result<()> {
            writer.send(&Msg::Denied(reason.into()))?;
            bail!("{reason}")
        };

        if proto != PROTO_VERSION {
            return deny("As versões do Redesk são diferentes. Atualize os dois aparelhos.");
        }
        let (allowed, password) = {
            let config = self.config.get();
            (config.allow_access, config.password.clone())
        };
        if !allowed {
            return deny("O acesso a este aparelho está desativado.");
        }
        if let Some(password) = password {
            if self.locked_out(addr.ip()) {
                return deny("Muitas tentativas erradas. Espere um minuto.");
            }
            writer.send(&Msg::PasswordRequired { salt: password.salt })?;
            reader.set_timeout(Duration::from_secs(120))?;
            let Msg::Password { proof } = reader.recv_limited(4096)? else { bail!("esperava a senha") };
            if !secure::same(&proof, &secure::password_proof(&password.key, &binding)) {
                let mut failures = self.failures.lock().unwrap();
                let entry = failures.entry(addr.ip()).or_insert((0, Instant::now()));
                *entry = (entry.0 + 1, Instant::now());
                drop(failures);
                std::thread::sleep(Duration::from_millis(500));
                writer.send(&Msg::Denied("Senha incorreta.".into()))?;
                bail!("senha incorreta");
            }
            self.failures.lock().unwrap().remove(&addr.ip());
        }

        let (can_control, own_name, max_bytes) = {
            let config = self.config.get();
            (!config.view_only, config.name.clone(), config.max_copy_mb * 1024 * 1024)
        };
        writer.send(&Msg::Welcome {
            name: own_name,
            os: std::env::consts::OS.into(),
            monitors: capture::monitor_infos(),
            can_control,
        })?;
        reader.set_timeout(IDLE_TIMEOUT)?;

        let key = self.next_key.fetch_add(1, Ordering::SeqCst);
        let session = Session { key, name: name.clone(), addr, since: Instant::now() };
        self.sessions.lock().unwrap().push((session, stream.try_clone()?));
        struct Listed<'a>(&'a Host, u64);
        impl Drop for Listed<'_> {
            fn drop(&mut self) {
                self.0.sessions.lock().unwrap().retain(|s| s.0.key != self.1);
                (self.0.on_change)();
            }
        }
        let _listed = Listed(self, key);
        (self.on_change)();
        platform::notify(&format!("{name} ({}) está acessando este computador.", addr.ip()));

        let out = Outbox::start(writer, stream);
        let capture = Capture::start(view, out.clone());
        struct Recording(Capture);
        impl Drop for Recording {
            fn drop(&mut self) {
                self.0.stop();
            }
        }
        let recording = Recording(capture);
        let capture = &recording.0;

        let mut clipboard =
            can_control.then(|| ClipboardSync::start(out.clone(), max_bytes, false, Arc::new(|_| ())));

        let (input, input_rx) = crossbeam_channel::unbounded::<Msg>();
        if can_control {
            let out = out.clone();
            std::thread::Builder::new().name("input".into()).spawn(move || match Injector::new() {
                Ok(mut injector) => {
                    for msg in input_rx {
                        match msg {
                            Msg::SelectMonitor(i) => injector.select_monitor(i as usize),
                            msg => injector.handle(msg),
                        }
                    }
                }
                Err(e) => out.send(Msg::Notice(format!("Só é possível ver a tela; controle indisponível: {e}"))),
            })?;
        }

        loop {
            match reader.recv()? {
                Msg::ScreenAck => capture.acknowledge(),
                Msg::View { w, h } => capture.set_view((w, h)),
                Msg::SelectMonitor(i) => {
                    capture.select_monitor(i as usize);
                    let _ = input.send(Msg::SelectMonitor(i));
                }
                Msg::Ping => {}
                msg @ (Msg::MouseMove { .. }
                | Msg::MouseButton { .. }
                | Msg::Scroll { .. }
                | Msg::Key { .. }
                | Msg::Text(_)) => {
                    if can_control {
                        let _ = input.send(msg);
                    }
                }
                msg => {
                    if let Some(clipboard) = &mut clipboard {
                        clipboard.handle(msg);
                    }
                }
            }
        }
    }
}
