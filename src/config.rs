use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::secure;

#[derive(Clone, Serialize, Deserialize)]
pub struct Password {
    pub salt: [u8; 16],
    pub key: [u8; 32],
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub name: String,
    pub private_key: Vec<u8>,
    /// Sem senha, qualquer aparelho da rede local entra direto.
    pub password: Option<Password>,
    pub allow_access: bool,
    pub view_only: bool,
    /// `None` até a primeira execução a partir de um local instalado.
    pub autostart: Option<bool>,
    pub open_fullscreen: bool,
    /// Limite de uma cópia de arquivos entre aparelhos, em MB.
    pub max_copy_mb: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            name: device_name(),
            private_key: Vec::new(),
            password: None,
            allow_access: true,
            view_only: false,
            autostart: None,
            open_fullscreen: false,
            max_copy_mb: 4096,
        }
    }
}

fn device_name() -> String {
    let name = hostname::get().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let name = name.trim_end_matches(".local").trim();
    if name.is_empty() { "Computador".into() } else { name.into() }
}

fn dir() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("REDESK_CONFIG_DIR") {
        return Ok(dir.into());
    }
    Ok(dirs::config_dir().context("sem pasta de configuração")?.join("redesk"))
}

impl Config {
    pub fn load() -> Result<Self> {
        let path = dir()?.join("config.json");
        let mut config: Config = match std::fs::read(&path) {
            Ok(data) => serde_json::from_slice(&data)
                .with_context(|| format!("configuração inválida em {}", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Config::default(),
            Err(e) => return Err(e).with_context(|| format!("não foi possível ler {}", path.display())),
        };
        if config.private_key.len() != 32 {
            config.private_key = secure::generate_private_key()?;
            config.save()?;
        }
        Ok(config)
    }

    pub fn save(&self) -> Result<()> {
        use std::io::Write;
        let dir = dir()?;
        std::fs::create_dir_all(&dir)?;
        let temp = dir.join(format!("config.{}.tmp", std::process::id()));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options.open(&temp)?.write_all(&serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(&temp, dir.join("config.json"))?;
        Ok(())
    }

    pub fn id(&self) -> String {
        secure::public_key(&self.private_key).map(|k| secure::device_id(&k)).unwrap_or_default()
    }

    pub fn set_password(&mut self, password: &str) -> Result<()> {
        self.password = if password.is_empty() {
            None
        } else {
            let mut salt = [0u8; 16];
            getrandom::fill(&mut salt).map_err(|e| anyhow::anyhow!("{e}"))?;
            Some(Password { salt, key: secure::password_key(password, &salt)? })
        };
        Ok(())
    }
}

#[derive(Clone)]
pub struct SharedConfig(Arc<Mutex<Config>>);

impl SharedConfig {
    pub fn new(config: Config) -> Self {
        Self(Arc::new(Mutex::new(config)))
    }

    pub fn get(&self) -> MutexGuard<'_, Config> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}
