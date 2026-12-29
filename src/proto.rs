//! Mensagens trocadas dentro do canal criptografado.

use serde::{Deserialize, Serialize};

pub const PROTO_VERSION: u16 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Key {
    Char(char),
    F(u8),
    Enter,
    Tab,
    Backspace,
    Escape,
    Delete,
    Insert,
    Home,
    End,
    PageUp,
    PageDown,
    Up,
    Down,
    Left,
    Right,
    PrintScreen,
    Shift,
    Ctrl,
    Alt,
    Super,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    Back,
    Forward,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MonitorInfo {
    pub name: String,
    pub width: u32,
    pub height: u32,
}

/// Um retângulo alterado da tela, comprimido em JPEG.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Patch {
    pub x: u32,
    pub y: u32,
    #[serde(with = "serde_bytes")]
    pub jpeg: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScreenUpdate {
    /// Tamanho da imagem completa; os retângulos ficam sempre dentro dela.
    pub width: u32,
    pub height: u32,
    pub patches: Vec<Patch>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Msg {
    Hello { proto: u16, name: String, os: String, view: (u32, u32) },
    PasswordRequired { salt: [u8; 16] },
    Password { proof: [u8; 32] },
    Welcome { name: String, os: String, monitors: Vec<MonitorInfo>, can_control: bool },
    Denied(String),

    Screen(ScreenUpdate),
    /// O visualizador já desenhou a última atualização e aceita outra.
    ScreenAck,
    View { w: u32, h: u32 },
    SelectMonitor(u8),

    // Entrada. Coordenadas de 0 a 1 em relação ao monitor escolhido.
    MouseMove { x: f32, y: f32 },
    MouseButton { button: MouseButton, down: bool },
    Scroll { dx: f32, dy: f32 },
    Key { key: Key, down: bool },
    Text(String),

    ClipText(String),
    FilesBegin { id: u64, bytes: u64 },
    /// `path` é relativo e usa `/`. Um arquivo é seguido por `size` bytes de `FileData`.
    FileEntry { id: u64, path: String, size: u64, dir: bool },
    FileData {
        id: u64,
        #[serde(with = "serde_bytes")]
        data: Vec<u8>,
    },
    FilesEnd { id: u64 },
    FilesCancel { id: u64 },

    Notice(String),
    Ping,
}
