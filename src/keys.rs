//! Traduz o teclado de quem controla para o aparelho controlado.
//!
//! Texto vai como texto, já com acentos e independente do layout de cada lado.
//! Atalhos e teclas especiais vão como teclas. Modificadores só são enviados
//! quando fazem parte de um atalho; assim um "A" maiúsculo é só um "A".

use std::collections::HashMap;

use winit::event::{ElementState, KeyEvent};
use winit::keyboard::{Key as WinitKey, KeyCode, NamedKey, PhysicalKey};
#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;

use crate::proto::{Key, Msg};

const IS_MAC: bool = cfg!(target_os = "macos");

pub struct Press {
    pub code: PhysicalKey,
    pub named: Option<Key>,
    /// A letra da tecla, sem considerar modificadores.
    pub base: Option<char>,
    pub text: Option<String>,
    pub down: bool,
}

impl Press {
    pub fn from_winit(event: &KeyEvent) -> Self {
        let base = match event.key_without_modifiers() {
            WinitKey::Character(s) => s.chars().next(),
            _ => None,
        };
        Self {
            code: event.physical_key,
            named: named_key(&event.logical_key),
            base,
            text: event.text.as_ref().map(|t| t.to_string()),
            down: event.state == ElementState::Pressed,
        }
    }
}

fn named_key(key: &WinitKey) -> Option<Key> {
    let WinitKey::Named(named) = key else { return None };
    Some(match named {
        NamedKey::Enter => Key::Enter,
        NamedKey::Tab => Key::Tab,
        NamedKey::Backspace => Key::Backspace,
        NamedKey::Escape => Key::Escape,
        NamedKey::Delete => Key::Delete,
        NamedKey::Insert => Key::Insert,
        NamedKey::Home => Key::Home,
        NamedKey::End => Key::End,
        NamedKey::PageUp => Key::PageUp,
        NamedKey::PageDown => Key::PageDown,
        NamedKey::ArrowUp => Key::Up,
        NamedKey::ArrowDown => Key::Down,
        NamedKey::ArrowLeft => Key::Left,
        NamedKey::ArrowRight => Key::Right,
        NamedKey::PrintScreen => Key::PrintScreen,
        NamedKey::Shift => Key::Shift,
        NamedKey::Control => Key::Ctrl,
        NamedKey::Alt => Key::Alt,
        NamedKey::Super | NamedKey::Meta => Key::Super,
        NamedKey::F1 => Key::F(1),
        NamedKey::F2 => Key::F(2),
        NamedKey::F3 => Key::F(3),
        NamedKey::F4 => Key::F(4),
        NamedKey::F5 => Key::F(5),
        NamedKey::F6 => Key::F(6),
        NamedKey::F7 => Key::F(7),
        NamedKey::F8 => Key::F(8),
        NamedKey::F9 => Key::F(9),
        NamedKey::F10 => Key::F(10),
        NamedKey::F11 => Key::F(11),
        NamedKey::F12 => Key::F(12),
        _ => return None,
    })
}

fn is_modifier(key: Key) -> bool {
    matches!(key, Key::Shift | Key::Ctrl | Key::Alt | Key::Super)
}

#[derive(Default)]
pub struct KeyTranslator {
    /// Trocar Cmd e Ctrl quando só um dos lados é Mac: Cmd+C vira Ctrl+C.
    pub swap_command: bool,
    /// Modificadores pressionados aqui e se já foram enviados.
    held: Vec<(PhysicalKey, Key, bool)>,
    /// Outra tecla foi usada desde o último modificador.
    used: bool,
    alt_gr: bool,
    down: HashMap<PhysicalKey, Key>,
}

impl KeyTranslator {
    fn map(&self, key: Key) -> Key {
        match key {
            Key::Super if self.swap_command => Key::Ctrl,
            Key::Ctrl if self.swap_command => Key::Super,
            key => key,
        }
    }

    fn holding(&self, key: Key) -> bool {
        self.held.iter().any(|h| h.1 == key)
    }

    /// Envia os modificadores pendentes, antes de um atalho ou clique.
    pub fn flush(&mut self) -> Vec<Msg> {
        self.used = true;
        let mut out = Vec::new();
        for i in 0..self.held.len() {
            if !self.held[i].2 {
                self.held[i].2 = true;
                out.push(Msg::Key { key: self.map(self.held[i].1), down: true });
            }
        }
        out
    }

    /// Solta tudo; usado quando a janela perde o foco.
    pub fn release_all(&mut self) -> Vec<Msg> {
        let mut out: Vec<_> = self.down.drain().map(|(_, key)| Msg::Key { key, down: false }).collect();
        for (_, key, sent) in std::mem::take(&mut self.held) {
            if sent {
                out.push(Msg::Key { key: self.map(key), down: false });
            }
        }
        self.alt_gr = false;
        out
    }

    pub fn handle(&mut self, press: Press) -> Vec<Msg> {
        // AltGr só serve para compor caracteres, que chegam prontos em `text`.
        if press.code == PhysicalKey::Code(KeyCode::AltRight) && !IS_MAC {
            self.alt_gr = press.down;
            return Vec::new();
        }
        if let Some(key) = press.named.filter(|k| is_modifier(*k)) {
            return self.modifier(press.code, key, press.down);
        }
        if !press.down {
            return self
                .down
                .remove(&press.code)
                .map(|key| vec![Msg::Key { key, down: false }])
                .unwrap_or_default();
        }

        if let Some(key) = press.named {
            let mut out = self.flush();
            out.push(Msg::Key { key, down: true });
            if IS_MAC && self.holding(Key::Super) {
                // O macOS não avisa quando uma tecla é solta com Cmd pressionado.
                out.push(Msg::Key { key, down: false });
            } else {
                self.down.insert(press.code, key);
            }
            return out;
        }

        let (ctrl, alt) = (self.holding(Key::Ctrl), self.holding(Key::Alt));
        let composing = self.alt_gr || (IS_MAC && alt && !ctrl);
        let is_text = !self.holding(Key::Super) && ((!ctrl && !alt) || composing);
        let printable = press.text.filter(|t| !t.is_empty() && !t.chars().any(char::is_control));
        if is_text {
            self.used = true;
            return printable.map(|t| vec![Msg::Text(t)]).unwrap_or_default();
        }
        let Some(c) = press.base else { return Vec::new() };
        let key = Key::Char(c.to_lowercase().next().unwrap_or(c));
        let mut out = self.flush();
        out.push(Msg::Key { key, down: true });
        out.push(Msg::Key { key, down: false });
        out
    }

    fn modifier(&mut self, code: PhysicalKey, key: Key, down: bool) -> Vec<Msg> {
        if down {
            if !self.held.iter().any(|h| h.0 == code) {
                self.held.push((code, key, false));
                self.used = false;
            }
            return Vec::new();
        }
        let Some(i) = self.held.iter().position(|h| h.0 == code) else { return Vec::new() };
        let (_, key, sent) = self.held.remove(i);
        let mapped = self.map(key);
        if sent {
            vec![Msg::Key { key: mapped, down: false }]
        } else if !self.used && matches!(mapped, Key::Super | Key::Alt) {
            // Toque isolado: abre o menu Iniciar ou a barra de menus.
            vec![Msg::Key { key: mapped, down: true }, Msg::Key { key: mapped, down: false }]
        } else {
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(code: KeyCode, named: Option<Key>, c: Option<(char, &str)>, down: bool) -> Press {
        Press {
            code: PhysicalKey::Code(code),
            named,
            base: c.map(|c| c.0),
            text: c.map(|c| c.1.to_string()),
            down,
        }
    }

    fn show(msgs: Vec<Msg>) -> String {
        msgs.iter()
            .map(|m| match m {
                Msg::Key { key, down } => format!("{}{key:?}", if *down { "+" } else { "-" }),
                Msg::Text(t) => format!("\"{t}\""),
                other => format!("{other:?}"),
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn capital_letters_and_accents_are_plain_text() {
        let mut k = KeyTranslator::default();
        assert_eq!(show(k.handle(press(KeyCode::ShiftLeft, Some(Key::Shift), None, true))), "");
        assert_eq!(show(k.handle(press(KeyCode::KeyA, None, Some(('a', "Ã")), true))), "\"Ã\"");
        assert_eq!(show(k.handle(press(KeyCode::KeyA, None, Some(('a', "Ã")), false))), "");
        assert_eq!(show(k.handle(press(KeyCode::ShiftLeft, Some(Key::Shift), None, false))), "");
    }

    #[test]
    fn command_becomes_control_on_the_other_system() {
        let mut k = KeyTranslator { swap_command: true, ..Default::default() };
        k.handle(press(KeyCode::SuperLeft, Some(Key::Super), None, true));
        assert_eq!(
            show(k.handle(press(KeyCode::KeyC, None, Some(('c', "c")), true))),
            "+Ctrl +Char('c') -Char('c')"
        );
        assert_eq!(show(k.handle(press(KeyCode::SuperLeft, Some(Key::Super), None, false))), "-Ctrl");
    }

    #[test]
    fn shift_is_sent_for_selection_and_clicks() {
        let mut k = KeyTranslator::default();
        k.handle(press(KeyCode::ShiftLeft, Some(Key::Shift), None, true));
        assert_eq!(show(k.handle(press(KeyCode::ArrowLeft, Some(Key::Left), None, true))), "+Shift +Left");
        assert_eq!(show(k.handle(press(KeyCode::ArrowLeft, Some(Key::Left), None, false))), "-Left");
        assert_eq!(show(k.release_all()), "-Shift");
    }

    #[test]
    fn a_lone_super_tap_opens_the_menu() {
        let mut k = KeyTranslator::default();
        k.handle(press(KeyCode::SuperLeft, Some(Key::Super), None, true));
        assert_eq!(show(k.handle(press(KeyCode::SuperLeft, Some(Key::Super), None, false))), "+Super -Super");
    }
}
