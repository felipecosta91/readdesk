//! Envio e recebimento de arquivos e pastas copiados.

use std::collections::HashSet;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail};

use crate::outbox::Outbox;
use crate::proto::Msg;

const BLOCK: usize = 60 * 1024;
const MAX_ENTRIES: usize = 100_000;
/// Cópias recebidas são apagadas depois deste tempo.
const KEEP_RECEIVED: Duration = Duration::from_secs(24 * 3600);

pub struct Entry {
    source: PathBuf,
    path: String,
    size: u64,
    dir: bool,
}

pub struct Plan {
    entries: Vec<Entry>,
    pub bytes: u64,
}

/// Lista tudo que será enviado. Links simbólicos ficam de fora.
pub fn plan(paths: &[PathBuf], max_bytes: u64) -> Result<Plan> {
    let mut plan = Plan { entries: Vec::new(), bytes: 0 };
    for path in paths {
        let name = path.file_name().context("não é possível copiar um disco inteiro")?;
        // Um atalho copiado diretamente vale pelo arquivo que ele aponta.
        let source = path.canonicalize().with_context(|| format!("{}", path.display()))?;
        add(&mut plan, &source, name.to_string_lossy().into_owned(), max_bytes)?;
    }
    Ok(plan)
}

fn add(plan: &mut Plan, source: &Path, path: String, max: u64) -> Result<()> {
    let meta = std::fs::symlink_metadata(source).with_context(|| format!("{}", source.display()))?;
    if !meta.is_dir() && !meta.is_file() {
        return Ok(());
    }
    let size = if meta.is_dir() { 0 } else { meta.len() };
    plan.bytes += size;
    if plan.bytes > max {
        bail!("a cópia passa do limite de {} MB", max / 1024 / 1024);
    }
    if plan.entries.len() >= MAX_ENTRIES {
        bail!("arquivos demais para copiar de uma vez");
    }
    plan.entries.push(Entry { source: source.into(), path: path.clone(), size, dir: meta.is_dir() });
    if meta.is_dir() {
        let mut children = std::fs::read_dir(source)?.collect::<Result<Vec<_>, _>>()?;
        children.sort_by_key(|c| c.file_name());
        for child in children {
            let name = child.file_name().to_string_lossy().into_owned();
            add(plan, &child.path(), format!("{path}/{name}"), max)?;
        }
    }
    Ok(())
}

/// Envia tudo. `Ok(false)` se foi cancelado por uma cópia mais nova ou pelo fim da sessão.
pub fn send(
    plan: &Plan,
    id: u64,
    out: &Outbox,
    cancelled: impl Fn() -> bool,
    progress: impl Fn(u64, u64),
) -> Result<bool> {
    out.send_bulk(Msg::FilesBegin { id, bytes: plan.bytes });
    let result = send_entries(plan, id, out, cancelled, progress);
    match &result {
        Ok(true) => out.send_bulk(Msg::FilesEnd { id }),
        _ => out.send_bulk(Msg::FilesCancel { id }),
    };
    result
}

fn send_entries(
    plan: &Plan,
    id: u64,
    out: &Outbox,
    cancelled: impl Fn() -> bool,
    progress: impl Fn(u64, u64),
) -> Result<bool> {
    let mut done = 0;
    for entry in &plan.entries {
        let header = Msg::FileEntry { id, path: entry.path.clone(), size: entry.size, dir: entry.dir };
        if cancelled() || !out.send_bulk(header) {
            return Ok(false);
        }
        if entry.dir {
            continue;
        }
        let mut file = File::open(&entry.source).with_context(|| format!("{}", entry.source.display()))?;
        let mut left = entry.size;
        while left > 0 {
            let mut data = vec![0; BLOCK.min(left as usize)];
            let n = file.read(&mut data)?;
            if n == 0 {
                bail!("{} mudou durante a cópia", entry.source.display());
            }
            data.truncate(n);
            left -= n as u64;
            done += n as u64;
            if cancelled() || !out.send_bulk(Msg::FileData { id, data }) {
                return Ok(false);
            }
            progress(done, plan.bytes);
        }
    }
    Ok(true)
}

pub fn received_root() -> PathBuf {
    std::env::var_os("REDESK_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| dirs::cache_dir().map(|d| d.join("redesk")))
        .unwrap_or_else(|| std::env::temp_dir().join("redesk"))
        .join("recebidos")
}

/// Apaga cópias antigas. Só mexe em pastas criadas por este programa.
pub fn clean_old() {
    let Ok(entries) = std::fs::read_dir(received_root()) else { return };
    for entry in entries.flatten() {
        let ours = entry.file_name().to_string_lossy().starts_with("copia-");
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|t| SystemTime::now().duration_since(t).is_ok_and(|age| age > KEEP_RECEIVED));
        if ours && old {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// Converte um caminho recebido em um caminho seguro abaixo da pasta de destino.
fn safe_path(path: &str) -> Result<PathBuf> {
    let mut out = PathBuf::new();
    for part in path.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            bail!("caminho inválido");
        }
        let mut name: String = part
            .chars()
            .map(|c| if c.is_control() || "\\:*?\"<>|".contains(c) { '_' } else { c })
            .collect();
        if cfg!(windows) {
            name = name.trim_end_matches(['.', ' ']).to_string();
            let stem = name.split('.').next().unwrap_or("").trim_end().to_uppercase();
            let reserved = matches!(stem.as_str(), "" | "CON" | "PRN" | "AUX" | "NUL")
                || (stem.len() == 4
                    && (stem.starts_with("COM") || stem.starts_with("LPT"))
                    && stem.ends_with(|c: char| c.is_ascii_digit()));
            if reserved {
                name.insert(0, '_');
            }
        }
        out.push(name);
    }
    Ok(out)
}

pub struct Receiver {
    pub id: u64,
    pub total: u64,
    pub done: u64,
    root: PathBuf,
    top: Vec<PathBuf>,
    seen: HashSet<PathBuf>,
    entries: usize,
    file: Option<(File, u64)>,
    finished: bool,
}

impl Receiver {
    pub fn begin(id: u64, total: u64, max_bytes: u64) -> Result<Self> {
        if total > max_bytes {
            bail!("a cópia passa do limite de {} MB deste aparelho", max_bytes / 1024 / 1024);
        }
        let mut random = [0u8; 8];
        getrandom::fill(&mut random).map_err(|e| anyhow::anyhow!("{e}"))?;
        let root = received_root().join(format!("copia-{:016x}", u64::from_be_bytes(random)));
        std::fs::create_dir_all(&root).with_context(|| format!("{}", root.display()))?;
        Ok(Self {
            id,
            total,
            done: 0,
            root,
            top: Vec::new(),
            seen: HashSet::new(),
            entries: 0,
            file: None,
            finished: false,
        })
    }

    pub fn entry(&mut self, path: &str, size: u64, dir: bool) -> Result<()> {
        self.close_file()?;
        self.entries += 1;
        if self.entries > MAX_ENTRIES {
            bail!("arquivos demais");
        }
        let relative = safe_path(path)?;
        let target = self.root.join(&relative);
        if relative.components().count() == 1 && self.seen.insert(target.clone()) {
            self.top.push(target.clone());
        }
        if dir {
            std::fs::create_dir_all(&target)?;
            return Ok(());
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = File::options()
            .write(true)
            .create_new(true)
            .open(&target)
            .with_context(|| format!("{}", target.display()))?;
        self.file = Some((file, size));
        Ok(())
    }

    pub fn data(&mut self, data: &[u8]) -> Result<()> {
        let (file, left) = self.file.as_mut().context("dados sem arquivo")?;
        let n = data.len() as u64;
        if n > *left || self.done + n > self.total {
            bail!("dados além do tamanho anunciado");
        }
        file.write_all(data)?;
        *left -= n;
        self.done += n;
        Ok(())
    }

    fn close_file(&mut self) -> Result<()> {
        if let Some((_, left)) = self.file.take()
            && left > 0
        {
            bail!("arquivo incompleto");
        }
        Ok(())
    }

    pub fn finish(mut self) -> Result<Vec<PathBuf>> {
        self.close_file()?;
        if self.top.is_empty() {
            bail!("nada foi recebido");
        }
        self.finished = true;
        Ok(std::mem::take(&mut self.top))
    }
}

/// Uma cópia interrompida não deixa pedaços no disco.
impl Drop for Receiver {
    fn drop(&mut self) {
        if !self.finished {
            self.file = None;
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("redesk-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn files_and_folders_arrive_identical() {
        let dir = temp("roundtrip");
        std::fs::create_dir_all(dir.join("pasta/vazia")).unwrap();
        let big: Vec<u8> = (0..500_000u32).map(|i| (i * 7) as u8).collect();
        std::fs::write(dir.join("pasta/relatório.bin"), &big).unwrap();
        std::fs::write(dir.join("vazio.txt"), b"").unwrap();

        let plan = plan(&[dir.join("pasta"), dir.join("vazio.txt")], u64::MAX).unwrap();
        assert_eq!(plan.bytes, big.len() as u64);
        let (out, _urgent, rx) = Outbox::detached();
        let sender = std::thread::spawn(move || send(&plan, 9, &out, || false, |_, _| ()).unwrap());

        let mut receiver = None;
        let paths = loop {
            match rx.recv().unwrap() {
                Msg::FilesBegin { id, bytes } => receiver = Some(Receiver::begin(id, bytes, u64::MAX).unwrap()),
                Msg::FileEntry { path, size, dir, .. } => {
                    receiver.as_mut().unwrap().entry(&path, size, dir).unwrap()
                }
                Msg::FileData { data, .. } => receiver.as_mut().unwrap().data(&data).unwrap(),
                Msg::FilesEnd { .. } => break receiver.take().unwrap().finish().unwrap(),
                other => panic!("{other:?}"),
            }
        };
        assert!(sender.join().unwrap());
        assert_eq!(paths.len(), 2);
        assert_eq!(std::fs::read(paths[0].join("relatório.bin")).unwrap(), big);
        assert!(paths[0].join("vazia").is_dir());
        assert_eq!(std::fs::read(&paths[1]).unwrap(), b"");
        std::fs::remove_dir_all(paths[0].parent().unwrap()).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn hostile_transfers_are_refused() {
        for path in ["../x", "a/../../x", "/etc/passwd", "", "a//b", "."] {
            assert!(safe_path(path).is_err(), "{path}");
        }
        assert_eq!(safe_path("C:\\x").unwrap(), PathBuf::from("C__x"));

        let mut r = Receiver::begin(1, 10, 100).unwrap();
        r.entry("a", 4, false).unwrap();
        assert!(r.data(b"12345").is_err());
        r.data(b"12").unwrap();
        assert!(r.entry("b", 1, false).is_err());
        let root = r.root.clone();
        drop(r);
        assert!(!root.exists());
        assert!(Receiver::begin(1, 101, 100).is_err());
    }

    #[test]
    fn copies_over_the_limit_are_refused() {
        let dir = temp("limit");
        std::fs::write(dir.join("a"), vec![0; 2000]).unwrap();
        assert!(plan(&[dir.join("a")], 1000).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
