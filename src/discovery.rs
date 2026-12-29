//! Descoberta automática: varre a faixa de IPs de cada rede local e escuta os
//! outros aparelhos fazendo o mesmo. Ninguém precisa ser cadastrado.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::config::SharedConfig;

const MAGIC: &[u8; 6] = b"RDSK\x00\x01";
const BROADCAST_EVERY: Duration = Duration::from_secs(3);
const SWEEP_EVERY: Duration = Duration::from_secs(12);
const EXPIRE_AFTER: Duration = Duration::from_secs(30);
/// Maior rede varrida por inteiro (/22). Em redes maiores varre o /24 do aparelho.
const MAX_SWEEP: u32 = 1024;
const MAX_DEVICES: usize = 512;

#[derive(Debug, Serialize, Deserialize)]
enum Packet {
    Probe(Announcement),
    Here(Announcement),
    Leaving { id: String },
    /// Só aceito da própria máquina: uma segunda execução pede a janela.
    ShowWindow,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Announcement {
    id: String,
    name: String,
    os: String,
    port: u16,
    password: bool,
    available: bool,
}

#[derive(Debug, Clone)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub os: String,
    pub addr: SocketAddr,
    pub password: bool,
    pub available: bool,
    addr_seen: Instant,
    pub last_seen: Instant,
}

#[derive(Clone)]
pub struct Discovery {
    socket: Arc<UdpSocket>,
    devices: Arc<Mutex<HashMap<String, Device>>>,
    config: SharedConfig,
    own_id: String,
    port: u16,
}

/// Endereços aceitos: apenas redes privadas, nunca a internet.
pub fn is_local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_private() || ip.is_link_local() || ip.is_loopback(),
        IpAddr::V6(ip) => ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local(),
    }
}

pub fn local_addresses() -> Vec<if_addrs::Ifv4Addr> {
    const VIRTUAL: [&str; 6] = ["docker", "br-", "veth", "virbr", "vEthernet", "vmnet"];
    if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|i| !VIRTUAL.iter().any(|v| i.name.starts_with(v)))
        .filter_map(|i| match i.addr {
            if_addrs::IfAddr::V4(v4) if !v4.ip.is_loopback() && is_local(v4.ip.into()) => Some(v4),
            _ => None,
        })
        .collect()
}

/// Todos os endereços a sondar a partir de um endereço local.
fn sweep_targets(ip: Ipv4Addr, prefix: u8) -> Vec<Ipv4Addr> {
    let size = |p: u8| 1u64 << (32 - u32::from(p.min(32)));
    let prefix = if size(prefix) > u64::from(MAX_SWEEP) { 24 } else { prefix };
    if prefix >= 31 {
        return Vec::new();
    }
    let size = size(prefix) as u32;
    let base = u32::from(ip) & !(size - 1);
    (1..size - 1).map(|i| Ipv4Addr::from(base + i)).filter(|t| *t != ip).collect()
}

fn encode(packet: &Packet) -> Vec<u8> {
    postcard::to_extend(packet, MAGIC.to_vec()).unwrap_or_default()
}

/// Nomes vêm da rede: sem caracteres de controle e com tamanho limitado.
pub fn clean_name(name: &str) -> String {
    let name: String = name.chars().filter(|c| !c.is_control()).take(64).collect();
    if name.trim().is_empty() { "Sem nome".into() } else { name }
}

/// Pede à instância que já está rodando nesta máquina para mostrar a janela.
/// Falso se quem ocupa a porta não é o Redesk.
pub fn show_running_instance(port: u16) -> bool {
    let ask = || -> std::io::Result<bool> {
        let socket = UdpSocket::bind("127.0.0.1:0")?;
        socket.set_read_timeout(Some(Duration::from_secs(1)))?;
        socket.send_to(&encode(&Packet::ShowWindow), ("127.0.0.1", port))?;
        let mut buf = [0u8; 2048];
        let (n, _) = socket.recv_from(&mut buf)?;
        Ok(buf[..n].starts_with(MAGIC))
    };
    ask().unwrap_or(false)
}

impl Discovery {
    pub fn start(
        config: SharedConfig,
        port: u16,
        on_change: impl Fn() + Send + 'static,
        on_show: impl Fn() + Send + 'static,
    ) -> Result<Self> {
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port))?;
        socket.set_broadcast(true)?;
        let own_id = config.get().id();
        let this = Self { socket: Arc::new(socket), devices: Default::default(), config, own_id, port };

        let listener = this.clone();
        std::thread::Builder::new().name("discovery-rx".into()).spawn(move || {
            let mut buf = [0u8; 2048];
            loop {
                match listener.socket.recv_from(&mut buf) {
                    Ok((n, from)) => {
                        if listener.handle(&buf[..n], from, &on_show) {
                            on_change();
                        }
                    }
                    // No Windows, um ICMP "porta fechada" de uma sonda aparece aqui.
                    Err(e) => {
                        log::debug!("descoberta: {e}");
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }
            }
        })?;

        let scanner = this.clone();
        std::thread::Builder::new().name("discovery-tx".into()).spawn(move || {
            let mut last_sweep: Option<Instant> = None;
            loop {
                let sweep = last_sweep.is_none_or(|t| t.elapsed() >= SWEEP_EVERY);
                if sweep {
                    last_sweep = Some(Instant::now());
                }
                scanner.scan(sweep);
                std::thread::sleep(BROADCAST_EVERY);
            }
        })?;
        Ok(this)
    }

    fn announcement(&self) -> Announcement {
        let config = self.config.get();
        Announcement {
            id: self.own_id.clone(),
            name: config.name.clone(),
            os: std::env::consts::OS.into(),
            port: self.port,
            password: config.password.is_some(),
            available: config.allow_access,
        }
    }

    fn scan(&self, sweep: bool) {
        let packet = encode(&Packet::Probe(self.announcement()));
        let _ = self.socket.send_to(&packet, (Ipv4Addr::BROADCAST, self.port));
        for net in local_addresses() {
            if let Some(broadcast) = net.broadcast {
                let _ = self.socket.send_to(&packet, (broadcast, self.port));
            }
            if !sweep {
                continue;
            }
            // Muitos roteadores descartam broadcast; por isso cada IP é sondado.
            for (i, target) in sweep_targets(net.ip, net.prefixlen).into_iter().enumerate() {
                let _ = self.socket.send_to(&packet, (target, self.port));
                if i % 16 == 15 {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }
    }

    pub fn refresh(&self) {
        let this = self.clone();
        std::thread::spawn(move || this.scan(true));
    }

    pub fn leave(&self) {
        let packet = encode(&Packet::Leaving { id: self.own_id.clone() });
        for device in self.devices() {
            let _ = self.socket.send_to(&packet, device.addr);
        }
    }

    fn handle(&self, data: &[u8], from: SocketAddr, on_show: &impl Fn()) -> bool {
        let Some(body) = data.strip_prefix(MAGIC) else { return false };
        let Ok(packet) = postcard::from_bytes::<Packet>(body) else { return false };
        if !is_local(from.ip()) {
            return false;
        }
        match packet {
            Packet::ShowWindow => {
                if from.ip().is_loopback() {
                    on_show();
                    let _ = self.socket.send_to(&encode(&Packet::Here(self.announcement())), from);
                }
                false
            }
            Packet::Leaving { id } => {
                let mut devices = self.devices.lock().unwrap();
                match devices.get(&id) {
                    Some(d) if d.addr.ip() == from.ip() => devices.remove(&id).is_some(),
                    _ => false,
                }
            }
            Packet::Probe(a) => {
                if a.id == self.own_id {
                    return false;
                }
                let _ = self.socket.send_to(&encode(&Packet::Here(self.announcement())), from);
                self.seen(a, from)
            }
            Packet::Here(a) => a.id != self.own_id && self.seen(a, from),
        }
    }

    fn seen(&self, a: Announcement, from: SocketAddr) -> bool {
        if a.id.len() != 32 || !a.id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return false;
        }
        let mut devices = self.devices.lock().unwrap();
        if devices.len() >= MAX_DEVICES && !devices.contains_key(&a.id) {
            return false;
        }
        let now = Instant::now();
        let addr = SocketAddr::new(from.ip(), a.port);
        let device = devices.entry(a.id.clone()).or_insert_with(|| Device {
            id: a.id.clone(),
            name: String::new(),
            os: String::new(),
            addr,
            password: false,
            available: false,
            addr_seen: now,
            last_seen: now,
        });
        // Com cabo e Wi-Fi ao mesmo tempo, fica no endereço atual enquanto ele responder.
        if device.addr == addr || device.addr_seen.elapsed() > EXPIRE_AFTER / 2 {
            device.addr = addr;
            device.addr_seen = now;
        }
        device.name = clean_name(&a.name);
        device.os = a.os.chars().take(16).collect();
        device.password = a.password;
        device.available = a.available;
        device.last_seen = now;
        true
    }

    pub fn devices(&self) -> Vec<Device> {
        let mut devices = self.devices.lock().unwrap();
        devices.retain(|_, d| d.last_seen.elapsed() < EXPIRE_AFTER);
        let mut list: Vec<_> = devices.values().cloned().collect();
        list.sort_by(|a, b| (a.name.to_lowercase(), &a.id).cmp(&(b.name.to_lowercase(), &b.id)));
        list
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sweeps_the_whole_subnet_except_itself() {
        let targets = sweep_targets(Ipv4Addr::new(192, 168, 1, 10), 24);
        assert_eq!(targets.len(), 253);
        assert!(targets.contains(&Ipv4Addr::new(192, 168, 1, 1)));
        assert!(targets.contains(&Ipv4Addr::new(192, 168, 1, 254)));
        assert!(!targets.contains(&Ipv4Addr::new(192, 168, 1, 10)));
        assert_eq!(sweep_targets(Ipv4Addr::new(10, 0, 5, 1), 22).len(), 1021);
    }

    #[test]
    fn huge_and_tiny_networks() {
        let targets = sweep_targets(Ipv4Addr::new(10, 1, 2, 3), 8);
        assert_eq!(targets.len(), 253);
        assert_eq!(targets[0], Ipv4Addr::new(10, 1, 2, 1));
        assert!(sweep_targets(Ipv4Addr::new(10, 1, 2, 3), 32).is_empty());
        assert!(sweep_targets(Ipv4Addr::new(10, 1, 2, 3), 0).len() == 253);
    }

    #[test]
    fn internet_addresses_are_refused() {
        for ip in ["8.8.8.8", "100.64.0.1", "172.32.0.1", "2001:4860::1"] {
            assert!(!is_local(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["10.0.0.1", "172.16.0.1", "192.168.0.1", "169.254.1.1", "127.0.0.1"] {
            assert!(is_local(ip.parse().unwrap()), "{ip}");
        }
    }
}
