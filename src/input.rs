//! Executa no aparelho controlado o mouse e o teclado recebidos.

use anyhow::{Result, anyhow};
use enigo::{Axis, Button, Direction, Enigo, Keyboard, Mouse, Settings};

use crate::capture::monitor_bounds;
use crate::proto::{Key, MouseButton, Msg};

pub struct Injector {
    enigo: Enigo,
    bounds: (f64, f64, f64, f64),
    buttons: Vec<MouseButton>,
    keys: Vec<Key>,
    scroll: (f32, f32),
}

impl Injector {
    pub fn new() -> Result<Self> {
        let enigo = Enigo::new(&Settings::default()).map_err(|e| anyhow!("{e}"))?;
        Ok(Self {
            enigo,
            bounds: monitor_bounds(0).ok_or_else(|| anyhow!("nenhum monitor"))?,
            buttons: Vec::new(),
            keys: Vec::new(),
            scroll: (0.0, 0.0),
        })
    }

    pub fn select_monitor(&mut self, index: usize) {
        if let Some(bounds) = monitor_bounds(index) {
            self.bounds = bounds;
        }
    }

    pub fn handle(&mut self, msg: Msg) {
        if let Err(e) = self.apply(msg) {
            log::warn!("entrada: {e}");
        }
    }

    fn apply(&mut self, msg: Msg) -> Result<()> {
        match msg {
            Msg::MouseMove { x, y } => {
                let (left, top, w, h) = self.bounds;
                let at = |v: f32, size: f64| {
                    let v = if v.is_finite() { f64::from(v.clamp(0.0, 1.0)) } else { 0.0 };
                    (v * size).min(size - 1.0).max(0.0)
                };
                self.move_to((left + at(x, w)).round() as i32, (top + at(y, h)).round() as i32)
            }
            Msg::MouseButton { button, down } => {
                self.buttons.retain(|b| *b != button);
                if down {
                    self.buttons.push(button);
                }
                self.button(button, down)
            }
            Msg::Scroll { dx, dy } => {
                if dx.is_finite() && dy.is_finite() {
                    self.scroll.0 = (self.scroll.0 + dx).clamp(-50.0, 50.0);
                    self.scroll.1 = (self.scroll.1 + dy).clamp(-50.0, 50.0);
                }
                let (x, y) = (self.scroll.0.trunc(), self.scroll.1.trunc());
                self.scroll.0 -= x;
                self.scroll.1 -= y;
                if x != 0.0 {
                    self.enigo.scroll(-x as i32, Axis::Horizontal)?;
                }
                if y != 0.0 {
                    self.enigo.scroll(-y as i32, Axis::Vertical)?;
                }
                Ok(())
            }
            Msg::Key { key, down } => {
                self.keys.retain(|k| *k != key);
                if down {
                    self.keys.push(key);
                }
                self.key(key, down)
            }
            Msg::Text(text) => {
                // Um modificador ainda pressionado transformaria o texto em atalho.
                let held: Vec<Key> = self
                    .keys
                    .iter()
                    .copied()
                    .filter(|k| matches!(k, Key::Shift | Key::Ctrl | Key::Alt | Key::Super))
                    .collect();
                for key in &held {
                    self.key(*key, false)?;
                }
                let typed = self.enigo.text(&text.replace('\0', ""));
                for key in &held {
                    self.key(*key, true)?;
                }
                Ok(typed?)
            }
            _ => Ok(()),
        }
    }

    fn button(&mut self, button: MouseButton, down: bool) -> Result<()> {
        let button = match button {
            MouseButton::Left => Button::Left,
            MouseButton::Right => Button::Right,
            MouseButton::Middle => Button::Middle,
            MouseButton::Back => Button::Back,
            MouseButton::Forward => Button::Forward,
        };
        Ok(self.enigo.button(button, direction(down))?)
    }

    fn key(&mut self, key: Key, down: bool) -> Result<()> {
        use enigo::Key as E;
        let mapped = match key {
            Key::Char(c) => {
                // No macOS, consultar o layout fora da thread principal derruba o processo.
                #[cfg(target_os = "macos")]
                return match mac_keycode(c) {
                    Some(code) => Ok(self.enigo.raw(code, direction(down))?),
                    None => Err(anyhow!("atalho sem tecla correspondente: {c:?}")),
                };
                #[cfg(not(target_os = "macos"))]
                E::Unicode(c)
            }
            Key::F(n) => match n {
                1 => E::F1,
                2 => E::F2,
                3 => E::F3,
                4 => E::F4,
                5 => E::F5,
                6 => E::F6,
                7 => E::F7,
                8 => E::F8,
                9 => E::F9,
                10 => E::F10,
                11 => E::F11,
                12 => E::F12,
                _ => return Err(anyhow!("tecla F{n} desconhecida")),
            },
            Key::Enter => E::Return,
            Key::Tab => E::Tab,
            Key::Backspace => E::Backspace,
            Key::Escape => E::Escape,
            Key::Delete => E::Delete,
            #[cfg(not(target_os = "macos"))]
            Key::Insert => E::Insert,
            #[cfg(not(target_os = "macos"))]
            Key::PrintScreen => E::PrintScr,
            #[cfg(target_os = "macos")]
            Key::Insert | Key::PrintScreen => return Ok(()),
            Key::Home => E::Home,
            Key::End => E::End,
            Key::PageUp => E::PageUp,
            Key::PageDown => E::PageDown,
            Key::Up => E::UpArrow,
            Key::Down => E::DownArrow,
            Key::Left => E::LeftArrow,
            Key::Right => E::RightArrow,
            Key::Shift => E::Shift,
            Key::Ctrl => E::Control,
            Key::Alt => E::Alt,
            Key::Super => E::Meta,
        };
        Ok(self.enigo.key(mapped, direction(down))?)
    }

    #[cfg(not(windows))]
    fn move_to(&mut self, x: i32, y: i32) -> Result<()> {
        Ok(self.enigo.move_mouse(x, y, enigo::Coordinate::Abs)?)
    }

    /// O enigo só conhece o monitor principal; aqui vale toda a área de trabalho.
    #[cfg(windows)]
    fn move_to(&mut self, x: i32, y: i32) -> Result<()> {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        let sent = unsafe {
            let left = i64::from(GetSystemMetrics(SM_XVIRTUALSCREEN));
            let top = i64::from(GetSystemMetrics(SM_YVIRTUALSCREEN));
            let w = i64::from(GetSystemMetrics(SM_CXVIRTUALSCREEN)).max(2);
            let h = i64::from(GetSystemMetrics(SM_CYVIRTUALSCREEN)).max(2);
            let scale = |v: i64, size: i64| ((v * 65536 + size / 2) / size) as i32;
            let mut input: INPUT = std::mem::zeroed();
            input.r#type = INPUT_MOUSE;
            input.Anonymous.mi.dx = scale(i64::from(x) - left, w);
            input.Anonymous.mi.dy = scale(i64::from(y) - top, h);
            input.Anonymous.mi.dwFlags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
            SendInput(1, &input, std::mem::size_of::<INPUT>() as i32)
        };
        if sent == 1 { Ok(()) } else { Err(anyhow!("o Windows recusou o movimento do mouse")) }
    }
}

/// Se a conexão cair no meio de um atalho, nada fica pressionado.
impl Drop for Injector {
    fn drop(&mut self) {
        for key in std::mem::take(&mut self.keys) {
            let _ = self.key(key, false);
        }
        for button in std::mem::take(&mut self.buttons) {
            let _ = self.button(button, false);
        }
    }
}

fn direction(down: bool) -> Direction {
    if down { Direction::Press } else { Direction::Release }
}

/// Tecla que produz o caractere no layout deste Mac ou, na falta dele, no ANSI.
#[cfg(target_os = "macos")]
fn mac_keycode(c: char) -> Option<u16> {
    const KEYS: &[(char, u16)] = &[
        ('a', 0), ('s', 1), ('d', 2), ('f', 3), ('h', 4), ('g', 5), ('z', 6), ('x', 7), ('c', 8),
        ('v', 9), ('b', 11), ('q', 12), ('w', 13), ('e', 14), ('r', 15), ('y', 16), ('t', 17),
        ('1', 18), ('2', 19), ('3', 20), ('4', 21), ('6', 22), ('5', 23), ('=', 24), ('9', 25),
        ('7', 26), ('-', 27), ('8', 28), ('0', 29), (']', 30), ('o', 31), ('u', 32), ('[', 33),
        ('i', 34), ('p', 35), ('l', 37), ('j', 38), ('\'', 39), ('k', 40), (';', 41), ('\\', 42),
        (',', 43), ('/', 44), ('n', 45), ('m', 46), ('.', 47), (' ', 49), ('`', 50), ('+', 24),
    ];
    crate::platform::mac_layout::keycode(c).or_else(|| KEYS.iter().find(|k| k.0 == c).map(|k| k.1))
}
