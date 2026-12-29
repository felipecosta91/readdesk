//! Fila de envio de uma sessão. Tela, entrada e texto passam na frente dos
//! arquivos, que são enviados em blocos pequenos no espaço que sobra.

use std::net::{Shutdown, TcpStream};
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender, bounded, unbounded};

use crate::proto::Msg;
use crate::secure::SecureWriter;

const PING_EVERY: Duration = Duration::from_secs(3);

#[derive(Clone)]
pub struct Outbox {
    urgent: Sender<Msg>,
    bulk: Sender<Msg>,
}

impl Outbox {
    /// Fila sem rede, para testes.
    pub fn detached() -> (Self, Receiver<Msg>, Receiver<Msg>) {
        let (urgent, urgent_rx) = unbounded();
        let (bulk, bulk_rx) = bounded(4);
        (Self { urgent, bulk }, urgent_rx, bulk_rx)
    }

    /// Começa a enviar. Se a rede falhar, `stream` é fechado e a leitura termina.
    /// Quando todas as cópias da fila somem, o que restou é enviado e a conexão fecha.
    pub fn start(mut writer: SecureWriter, stream: TcpStream) -> Self {
        let (outbox, urgent, bulk) = Self::detached();
        std::thread::spawn(move || {
            let mut bulk_open = true;
            loop {
                let next = if let Ok(msg) = urgent.try_recv() {
                    Some(msg)
                } else if bulk_open {
                    crossbeam_channel::select! {
                        recv(urgent) -> m => match m { Ok(m) => Some(m), Err(_) => break },
                        recv(bulk) -> m => match m {
                            Ok(m) => Some(m),
                            Err(_) => { bulk_open = false; continue }
                        },
                        default(PING_EVERY) => Some(Msg::Ping),
                    }
                } else {
                    match urgent.recv() {
                        Ok(m) => Some(m),
                        Err(_) => break,
                    }
                };
                if let Some(msg) = next
                    && let Err(e) = writer.send(&msg)
                {
                    log::info!("envio encerrado: {e}");
                    break;
                }
            }
            let _ = stream.shutdown(Shutdown::Both);
        });
        outbox
    }

    pub fn send(&self, msg: Msg) {
        let _ = self.urgent.send(msg);
    }

    /// Bloqueia enquanto a rede estiver ocupada. `false` se a sessão acabou.
    pub fn send_bulk(&self, msg: Msg) -> bool {
        self.bulk.send(msg).is_ok()
    }
}
