//! Canal criptografado e autenticado sobre TCP (Noise XX).
//!
//! Cada aparelho tem um par de chaves permanente; o identificador mostrado na
//! interface é derivado da chave pública, então dá para conferir que quem
//! atendeu é mesmo o aparelho escolhido na lista.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use blake2::{Blake2s256, Digest};
use snow::StatelessTransportState;

use crate::proto::Msg;

const PATTERN: &str = "Noise_XX_25519_ChaChaPoly_BLAKE2s";
const PROLOGUE: &[u8] = b"redesk/1";
const MAX_NOISE: usize = 65535;
const TAG: usize = 16;
const MAX_CHUNK: usize = MAX_NOISE - TAG;
/// Limite de uma mensagem; uma tela 8K em JPEG cabe com folga.
const MAX_MESSAGE: usize = 64 * 1024 * 1024;
/// Sem nenhum dado por este tempo (há pings a cada 3 s), a sessão caiu.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(15);

pub fn generate_private_key() -> Result<Vec<u8>> {
    let builder = snow::Builder::new(PATTERN.parse()?);
    Ok(builder.generate_keypair()?.private)
}

pub fn public_key(private: &[u8]) -> Result<Vec<u8>> {
    use snow::resolvers::CryptoResolver;
    let mut dh = snow::resolvers::DefaultResolver
        .resolve_dh(&snow::params::DHChoice::Curve25519)
        .context("X25519 indisponível")?;
    if private.len() != 32 {
        bail!("chave privada inválida");
    }
    dh.set(private);
    Ok(dh.pubkey().to_vec())
}

pub fn device_id(public: &[u8]) -> String {
    let hash = Blake2s256::digest(public);
    hash[..16].iter().map(|b| format!("{b:02x}")).collect()
}

/// Forma curta do identificador, para leitura humana: `123 456 789`.
pub fn short_id(id: &str) -> String {
    let n = u64::from_str_radix(id.get(..15).unwrap_or("0"), 16).unwrap_or(0) % 1_000_000_000;
    format!("{:03} {:03} {:03}", n / 1_000_000, n / 1000 % 1000, n % 1000)
}

pub struct Channel {
    pub reader: SecureReader,
    pub writer: SecureWriter,
    pub remote_id: String,
    /// Valor único desta conexão; amarra a senha a ela.
    pub binding: Vec<u8>,
}

pub struct SecureReader {
    stream: TcpStream,
    noise: Arc<StatelessTransportState>,
    nonce: u64,
    buffer: Vec<u8>,
    pos: usize,
    cipher: Vec<u8>,
    plain: Vec<u8>,
}

pub struct SecureWriter {
    stream: TcpStream,
    noise: Arc<StatelessTransportState>,
    nonce: u64,
    out: Vec<u8>,
}

fn write_packet(stream: &mut TcpStream, data: &[u8]) -> Result<()> {
    let mut packet = (data.len() as u16).to_be_bytes().to_vec();
    packet.extend_from_slice(data);
    stream.write_all(&packet)?;
    Ok(())
}

fn read_packet(stream: &mut TcpStream, out: &mut Vec<u8>) -> Result<()> {
    let mut len = [0u8; 2];
    stream.read_exact(&mut len)?;
    out.resize(u16::from_be_bytes(len) as usize, 0);
    stream.read_exact(out)?;
    Ok(())
}

pub fn handshake(mut stream: TcpStream, private: &[u8], initiator: bool) -> Result<Channel> {
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(Duration::from_secs(8)))?;
    stream.set_write_timeout(Some(IDLE_TIMEOUT))?;
    // Buffer pequeno: uma cópia de arquivo não pode atrasar a imagem da tela.
    let _ = socket2::SockRef::from(&stream).set_send_buffer_size(512 * 1024);

    let builder = snow::Builder::new(PATTERN.parse()?)
        .local_private_key(private)?
        .prologue(PROLOGUE)?;
    let mut hs = if initiator { builder.build_initiator()? } else { builder.build_responder()? };

    let mut buf = vec![0u8; MAX_NOISE];
    let mut packet = Vec::new();
    while !hs.is_handshake_finished() {
        if hs.is_my_turn() {
            let n = hs.write_message(&[], &mut buf)?;
            write_packet(&mut stream, &buf[..n])?;
        } else {
            read_packet(&mut stream, &mut packet)?;
            hs.read_message(&packet, &mut buf).context("o outro lado não fala o protocolo do Redesk")?;
        }
    }
    let remote_id = device_id(hs.get_remote_static().context("aparelho sem identidade")?);
    let binding = hs.get_handshake_hash().to_vec();
    let noise = Arc::new(hs.into_stateless_transport_mode()?);
    Ok(Channel {
        reader: SecureReader {
            stream: stream.try_clone()?,
            noise: noise.clone(),
            nonce: 0,
            buffer: Vec::new(),
            pos: 0,
            cipher: Vec::new(),
            plain: vec![0; MAX_NOISE],
        },
        writer: SecureWriter { stream, noise, nonce: 0, out: Vec::new() },
        remote_id,
        binding,
    })
}

impl SecureWriter {
    pub fn send(&mut self, msg: &Msg) -> Result<()> {
        let mut plain = vec![0u8; 4];
        plain = postcard::to_extend(msg, plain)?;
        let len = plain.len() - 4;
        if len > MAX_MESSAGE {
            bail!("mensagem grande demais");
        }
        plain[..4].copy_from_slice(&(len as u32).to_be_bytes());

        self.out.clear();
        for chunk in plain.chunks(MAX_CHUNK) {
            let start = self.out.len();
            self.out.resize(start + 2 + chunk.len() + TAG, 0);
            let n = self.noise.write_message(self.nonce, chunk, &mut self.out[start + 2..])?;
            self.nonce += 1;
            self.out[start..start + 2].copy_from_slice(&(n as u16).to_be_bytes());
        }
        self.stream.write_all(&self.out)?;
        Ok(())
    }
}

impl SecureReader {
    /// Depois da autenticação o tempo de espera passa a ser o de sessão ociosa.
    pub fn set_timeout(&self, timeout: Duration) -> Result<()> {
        Ok(self.stream.set_read_timeout(Some(timeout))?)
    }

    fn fill(&mut self, wanted: usize) -> Result<()> {
        while self.buffer.len() - self.pos < wanted {
            read_packet(&mut self.stream, &mut self.cipher)?;
            let n = self.noise.read_message(self.nonce, &self.cipher, &mut self.plain)?;
            self.nonce += 1;
            self.buffer.extend_from_slice(&self.plain[..n]);
        }
        Ok(())
    }

    pub fn recv(&mut self) -> Result<Msg> {
        self.recv_limited(MAX_MESSAGE)
    }

    /// Antes de autenticar, quem conecta não pode nos fazer reservar memória.
    pub fn recv_limited(&mut self, limit: usize) -> Result<Msg> {
        self.fill(4)?;
        let len = u32::from_be_bytes(self.buffer[self.pos..self.pos + 4].try_into()?) as usize;
        if len > limit {
            bail!("mensagem grande demais");
        }
        self.fill(4 + len)?;
        let body = self.pos + 4;
        let msg = postcard::from_bytes(&self.buffer[body..body + len])?;
        self.pos = body + len;
        if self.pos == self.buffer.len() {
            self.buffer.clear();
            self.pos = 0;
        } else if self.pos > 1 << 20 {
            self.buffer.drain(..self.pos);
            self.pos = 0;
        }
        Ok(msg)
    }
}

/// Chave derivada da senha. É isto que fica salvo, nunca a senha.
pub fn password_key(password: &str, salt: &[u8; 16]) -> Result<[u8; 32]> {
    let mut key = [0u8; 32];
    argon2::Argon2::default()
        .hash_password_into(password.as_bytes(), salt, &mut key)
        .map_err(|e| anyhow::anyhow!("argon2: {e}"))?;
    Ok(key)
}

pub fn password_proof(key: &[u8; 32], binding: &[u8]) -> [u8; 32] {
    let mut hash = Blake2s256::new();
    hash.update(b"redesk password proof");
    hash.update(key);
    hash.update(binding);
    hash.finalize().into()
}

pub fn same(a: &[u8; 32], b: &[u8; 32]) -> bool {
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn pair() -> (Channel, Channel, String) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server_key = generate_private_key().unwrap();
        let id = device_id(&public_key(&server_key).unwrap());
        let server = std::thread::spawn(move || {
            handshake(listener.accept().unwrap().0, &server_key, false).unwrap()
        });
        let client =
            handshake(TcpStream::connect(addr).unwrap(), &generate_private_key().unwrap(), true)
                .unwrap();
        (client, server.join().unwrap(), id)
    }

    #[test]
    fn large_and_small_messages_round_trip() {
        let (mut client, mut server, id) = pair();
        assert_eq!(client.remote_id, id);
        assert_eq!(client.binding, server.binding);
        let data: Vec<u8> = (0..3_000_000u32).map(|i| i as u8).collect();
        let expected = data.clone();
        let sender = std::thread::spawn(move || {
            client.writer.send(&Msg::Text("olá ção".into())).unwrap();
            client.writer.send(&Msg::FileData { id: 7, data }).unwrap();
            client.writer.send(&Msg::Ping).unwrap();
        });
        assert!(matches!(server.reader.recv().unwrap(), Msg::Text(t) if t == "olá ção"));
        assert!(matches!(server.reader.recv().unwrap(), Msg::FileData { id: 7, data } if data == expected));
        assert!(matches!(server.reader.recv().unwrap(), Msg::Ping));
        sender.join().unwrap();
    }

    #[test]
    fn unauthenticated_peers_cannot_send_big_messages() {
        let (mut client, mut server, _) = pair();
        client.writer.send(&Msg::Text("x".repeat(10_000))).unwrap();
        assert!(server.reader.recv_limited(4096).is_err());
    }

    #[test]
    fn password_proof_depends_on_password_and_connection() {
        let salt = [3; 16];
        let key = password_key("segredo", &salt).unwrap();
        assert_ne!(key, password_key("Segredo", &salt).unwrap());
        assert_ne!(password_proof(&key, b"a"), password_proof(&key, b"b"));
    }
}
