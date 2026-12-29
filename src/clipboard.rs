//! Área de transferência compartilhada durante uma sessão, nos dois sentidos.
//!
//! Arquivos são transferidos assim que copiados; quando chegam, entram na área
//! de transferência do outro lado como arquivos locais e podem ser colados.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{Result, anyhow};
use clipboard_rs::{
    Clipboard, ClipboardContext, ClipboardHandler, ClipboardWatcher, ClipboardWatcherContext, WatcherShutdown,
};

use crate::files;
use crate::outbox::Outbox;
use crate::proto::Msg;

const MAX_TEXT: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub enum Progress {
    Sending { done: u64, total: u64 },
    Receiving { done: u64, total: u64 },
    /// Arquivos do outro aparelho prontos para colar aqui.
    Ready(usize),
    /// Arquivos daqui prontos para colar no outro aparelho.
    Sent,
    Failed(String),
    Idle,
}

type OnProgress = Arc<dyn Fn(Progress) + Send + Sync>;

#[derive(Debug, Clone, PartialEq)]
enum Content {
    Text(String),
    Files(Vec<PathBuf>),
}

struct Shared {
    out: Outbox,
    /// Último conteúdo visto ou colocado por nós; evita que ele volte em eco.
    last: Mutex<Option<Content>>,
    /// Só a cópia mais recente interessa; as anteriores são interrompidas.
    transfer: AtomicU64,
    max_bytes: u64,
    progress: OnProgress,
}

pub struct ClipboardSync {
    shared: Arc<Shared>,
    incoming: Option<files::Receiver>,
    watcher: Option<WatcherShutdown>,
}

/// Um único contexto por processo: no Linux ele é o dono do que foi copiado e
/// precisa continuar existindo para que outros programas consigam colar.
fn context() -> Result<MutexGuard<'static, ClipboardContext>> {
    static CONTEXT: Mutex<Option<&'static Mutex<ClipboardContext>>> = Mutex::new(None);
    let mut slot = CONTEXT.lock().unwrap_or_else(|e| e.into_inner());
    let context = match *slot {
        Some(context) => context,
        None => {
            let new = ClipboardContext::new().map_err(|e| anyhow!("área de transferência: {e}"))?;
            *slot.insert(Box::leak(Box::new(Mutex::new(new))))
        }
    };
    Ok(context.lock().unwrap_or_else(|e| e.into_inner()))
}

fn read() -> Option<Content> {
    let ctx = context().ok()?;
    // Um arquivo copiado também traz o nome como texto; arquivos têm prioridade.
    if let Ok(files) = ctx.get_files()
        && !files.is_empty()
    {
        return Some(Content::Files(files.iter().map(|f| local_path(f)).collect()));
    }
    ctx.get_text().ok().filter(|t| !t.is_empty()).map(Content::Text)
}

/// Alguns sistemas entregam `file:///um%20arquivo` em vez do caminho.
fn local_path(file: &str) -> PathBuf {
    let Some(rest) = file.trim().strip_prefix("file://") else { return file.into() };
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = rest.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok());
        match hex.filter(|_| bytes[i] == b'%') {
            Some(b) => {
                out.push(b);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    PathBuf::from(String::from_utf8_lossy(&out).into_owned())
}

/// Formato que cada sistema espera ao receber arquivos. No Linux os gerenciadores
/// de arquivos leem URLs, então espaços e acentos precisam ser codificados.
fn clipboard_path(path: &Path) -> String {
    if !cfg!(target_os = "linux") {
        return path.to_string_lossy().into_owned();
    }
    let mut url = String::from("file://");
    for b in path.to_string_lossy().bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
            url.push(b as char);
        } else {
            url.push_str(&format!("%{b:02X}"));
        }
    }
    url
}

struct Watch(Arc<Shared>);

impl ClipboardHandler for Watch {
    fn on_clipboard_change(&mut self) {
        // O programa que copiou pode ainda estar segurando a área de transferência.
        std::thread::sleep(Duration::from_millis(30));
        self.0.share_current();
    }
}

impl Shared {
    fn share_current(self: &Arc<Self>) {
        let Some(content) = read() else { return };
        {
            let mut last = self.last.lock().unwrap();
            if last.as_ref() == Some(&content) {
                return;
            }
            *last = Some(content.clone());
        }
        let id = self.transfer.fetch_add(1, Ordering::SeqCst) + 1;
        match content {
            Content::Text(text) if text.len() <= MAX_TEXT => self.out.send(Msg::ClipText(text)),
            Content::Text(_) => (self.progress)(Progress::Failed("texto grande demais para copiar".into())),
            Content::Files(paths) => {
                let received = files::received_root();
                if paths.iter().all(|p| p.starts_with(&received)) {
                    return;
                }
                let this = self.clone();
                std::thread::spawn(move || this.send_files(id, &paths));
            }
        }
    }

    fn send_files(&self, id: u64, paths: &[PathBuf]) {
        let cancelled = || self.transfer.load(Ordering::SeqCst) != id;
        let result = files::plan(paths, self.max_bytes).and_then(|plan| {
            (self.progress)(Progress::Sending { done: 0, total: plan.bytes });
            files::send(&plan, id, &self.out, cancelled, |done, total| {
                (self.progress)(Progress::Sending { done, total })
            })
        });
        match result {
            Ok(true) => (self.progress)(Progress::Sent),
            Ok(false) => (self.progress)(Progress::Idle),
            Err(e) => (self.progress)(Progress::Failed(format!("{e:#}"))),
        }
    }
}

impl ClipboardSync {
    /// `share_now`: quem controla leva consigo o que já tinha copiado.
    pub fn start(out: Outbox, max_bytes: u64, share_now: bool, progress: OnProgress) -> Self {
        files::clean_old();
        let shared = Arc::new(Shared {
            out,
            last: Mutex::new(None),
            transfer: AtomicU64::new(0),
            max_bytes,
            progress,
        });
        if share_now {
            shared.share_current();
        } else {
            *shared.last.lock().unwrap() = read();
        }
        let watcher = match ClipboardWatcherContext::new() {
            Ok(mut watcher) => {
                let stop = watcher.add_handler(Watch(shared.clone())).get_shutdown_channel();
                std::thread::Builder::new()
                    .name("clipboard".into())
                    .spawn(move || watcher.start_watch())
                    .ok()
                    .map(|_| stop)
            }
            Err(e) => {
                log::warn!("sem acompanhamento da área de transferência: {e}");
                None
            }
        };
        Self { shared, incoming: None, watcher }
    }

    /// Trata as mensagens de área de transferência; devolve as outras.
    pub fn handle(&mut self, msg: Msg) -> Option<Msg> {
        let result = match msg {
            Msg::ClipText(text) => self.set(Content::Text(text)),
            Msg::FilesBegin { id, bytes } => {
                self.incoming = None;
                files::Receiver::begin(id, bytes, self.shared.max_bytes).map(|r| {
                    self.incoming = Some(r);
                    (self.shared.progress)(Progress::Receiving { done: 0, total: bytes });
                })
            }
            Msg::FileEntry { id, path, size, dir } => match self.current(id) {
                Some(r) => r.entry(&path, size, dir),
                None => Ok(()),
            },
            Msg::FileData { id, data } => {
                let written = self.current(id).map(|r| r.data(&data).map(|()| (r.done, r.total)));
                written.transpose().map(|state| {
                    if let Some((done, total)) = state {
                        (self.shared.progress)(Progress::Receiving { done, total });
                    }
                })
            }
            Msg::FilesEnd { id } => match self.incoming.take_if(|r| r.id == id) {
                Some(r) => r.finish().and_then(|paths| {
                    let count = paths.len();
                    self.set(Content::Files(paths))?;
                    (self.shared.progress)(Progress::Ready(count));
                    Ok(())
                }),
                None => Ok(()),
            },
            Msg::FilesCancel { id } => {
                if self.incoming.take_if(|r| r.id == id).is_some() {
                    (self.shared.progress)(Progress::Idle);
                }
                Ok(())
            }
            other => return Some(other),
        };
        if let Err(e) = result {
            self.incoming = None;
            (self.shared.progress)(Progress::Failed(format!("{e:#}")));
        }
        None
    }

    fn current(&mut self, id: u64) -> Option<&mut files::Receiver> {
        self.incoming.as_mut().filter(|r| r.id == id)
    }

    fn set(&self, content: Content) -> Result<()> {
        // Registrado antes de copiar: o aviso de mudança pode chegar no meio.
        *self.shared.last.lock().unwrap() = Some(content.clone());
        // O que estava sendo enviado daqui já não é a cópia mais recente.
        self.shared.transfer.fetch_add(1, Ordering::SeqCst);
        let ctx = context()?;
        match content {
            Content::Text(text) => ctx.set_text(text),
            Content::Files(paths) => ctx.set_files(paths.iter().map(|p| clipboard_path(p)).collect()),
        }
        .map_err(|e| anyhow!("área de transferência: {e}"))
    }
}

impl Drop for ClipboardSync {
    fn drop(&mut self) {
        self.shared.transfer.fetch_add(1, Ordering::SeqCst);
        if let Some(watcher) = self.watcher.take() {
            watcher.stop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_urls_become_paths() {
        assert_eq!(local_path("file:///tmp/um%20arquivo%C3%A7"), PathBuf::from("/tmp/um arquivoç"));
        assert_eq!(local_path(&clipboard_path(Path::new("/tmp/é 50%"))), PathBuf::from("/tmp/é 50%"));
        assert_eq!(local_path("/tmp/100%"), PathBuf::from("/tmp/100%"));
        assert_eq!(local_path("file:///tmp/100%"), PathBuf::from("/tmp/100%"));
    }
}
