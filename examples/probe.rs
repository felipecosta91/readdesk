//! Cliente de linha de comando para testar uma sessão sem abrir janela.
//!
//!   probe discover 6
//!   probe definir-senha segredo
//!   probe 192.168.0.10 [senha:x] mouse:0.5,0.5 clique texto:olá tecla:Ctrl+a espera:500 foto:tela.png

use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use redesk::client::{Client, Status, Target, parse_address};
use redesk::config::{Config, SharedConfig};
use redesk::discovery::Discovery;
use redesk::proto::{Key, MouseButton, Msg};

struct Canvas {
    size: (u32, u32),
    rgba: Vec<u8>,
    updates: u32,
}

impl Canvas {
    fn pump(&mut self, client: &Client, time: Duration) {
        let end = Instant::now() + time;
        loop {
            let (size, tiles, updates) = {
                let mut s = client.state();
                (s.screen, std::mem::take(&mut s.tiles), std::mem::take(&mut s.updates))
            };
            if size != self.size {
                self.size = size;
                self.rgba = vec![0; size.0 as usize * size.1 as usize * 4];
            }
            for t in tiles {
                for y in 0..t.h {
                    let at = ((t.y + y) * size.0 as usize + t.x) * 4;
                    self.rgba[at..at + t.w * 4].copy_from_slice(&t.rgba[y * t.w * 4..(y + 1) * t.w * 4]);
                }
            }
            self.updates += updates;
            for _ in 0..updates {
                client.send(Msg::ScreenAck);
            }
            if Instant::now() >= end {
                return;
            }
            std::thread::sleep(Duration::from_millis(4));
        }
    }
}

fn key(name: &str) -> Result<Key> {
    Ok(match name {
        "Ctrl" => Key::Ctrl,
        "Shift" => Key::Shift,
        "Alt" => Key::Alt,
        "Super" => Key::Super,
        "Enter" => Key::Enter,
        "Backspace" => Key::Backspace,
        "Left" => Key::Left,
        "Home" => Key::Home,
        c if c.chars().count() == 1 => Key::Char(c.chars().next().unwrap()),
        other => bail!("tecla desconhecida: {other}"),
    })
}

fn main() -> Result<()> {
    env_logger::init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut config = Config::load()?;
    if args[0] == "definir-senha" {
        config.set_password(&args[1])?;
        return config.save();
    }
    if args[0] == "discover" {
        let d = Discovery::start(SharedConfig::new(config), redesk::port(), || (), || ())?;
        std::thread::sleep(Duration::from_secs(args[1].parse()?));
        for x in d.devices() {
            println!("{} | {} | {} | senha={} | {}", x.name, x.os, x.addr, x.password, x.id);
        }
        return Ok(());
    }
    let target = Target { addr: parse_address(&args[0], redesk::port())?, name: args[0].clone(), id: None };
    let view = std::env::var("VIEW").ok().and_then(|v| {
        let (w, h) = v.split_once('x')?;
        Some((w.parse().ok()?, h.parse().ok()?))
    });
    let client = Client::connect(target, config, view.unwrap_or((1920, 1080)), || ());
    let start = Instant::now();
    loop {
        let status = client.state().status.clone();
        match status {
            Status::Active => break,
            Status::PasswordNeeded => {
                let p = args.iter().find_map(|a| a.strip_prefix("senha:")).context("precisa de senha")?;
                client.answer_password(p.into());
            }
            Status::Closed(e) => bail!("{e}"),
            Status::Connecting if start.elapsed().as_secs() > 15 => bail!("tempo esgotado"),
            Status::Connecting => {}
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    {
        let s = client.state();
        println!("conectado a {} ({}) monitores={:?} controle={}", s.name, s.os, s.monitors, s.can_control);
    }
    let mut canvas = Canvas { size: (0, 0), rgba: Vec::new(), updates: 0 };
    canvas.pump(&client, Duration::from_millis(1500));
    for arg in &args[1..] {
        let (name, value) = arg.split_once(':').unwrap_or((arg, ""));
        match name {
            "senha" => {}
            "texto" => value.chars().for_each(|c| client.send(Msg::Text(c.into()))),
            "tecla" => {
                let keys = value.split('+').map(key).collect::<Result<Vec<_>>>()?;
                keys.iter().for_each(|k| client.send(Msg::Key { key: *k, down: true }));
                keys.iter().rev().for_each(|k| client.send(Msg::Key { key: *k, down: false }));
            }
            "mouse" => {
                let (x, y) = value.split_once(',').context("mouse:x,y")?;
                client.send(Msg::MouseMove { x: x.parse()?, y: y.parse()? });
            }
            "clique" => {
                client.send(Msg::MouseButton { button: MouseButton::Left, down: true });
                client.send(Msg::MouseButton { button: MouseButton::Left, down: false });
            }
            "espera" => canvas.pump(&client, Duration::from_millis(value.parse()?)),
            "foto" => {
                image::save_buffer(value, &canvas.rgba, canvas.size.0, canvas.size.1, image::ColorType::Rgba8)?;
                println!("{value}: {:?}, {} atualizações", canvas.size, canvas.updates);
            }
            other => bail!("ação desconhecida: {other}"),
        }
        canvas.pump(&client, Duration::from_millis(150));
    }
    let s = client.state();
    println!("status={:?} cópia={:?} aviso={:?}", s.status, s.progress, s.notice.as_ref().map(|n| &n.0));
    Ok(())
}
