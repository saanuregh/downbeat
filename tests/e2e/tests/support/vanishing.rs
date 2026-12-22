//! A database whose host can vanish, as in a failover: every connection open at that moment goes
//! silent without being closed, what it had not committed is lost, and new connections work.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};

use super::Database;

/// The one way the product under test reaches its database; the test's own pool goes around it.
pub struct Host {
    /// Whether each connection made so far has gone silent.
    connections: Arc<Mutex<Vec<Arc<AtomicBool>>>>,
    /// The statement whose connection goes silent as it is sent, once.
    trap: Trap,
}

type Trap = Arc<Mutex<Option<&'static str>>>;

impl Host {
    /// A fresh database whose `url` goes through a host that can vanish.
    pub async fn fresh() -> (Database, Host) {
        let mut database = Database::fresh().await;
        let address = database.url.split('@').nth(1).and_then(|rest| rest.split('/').next()).unwrap().to_owned();
        let connections: Arc<Mutex<Vec<Arc<AtomicBool>>>> = Arc::default();
        let trap = Trap::default();
        let (known, trapped, target) = (Arc::clone(&connections), Arc::clone(&trap), address.clone());
        let (listening, port) = std::sync::mpsc::channel();
        // On a thread of its own, so a test that blocks its thread does not stall the connections.
        std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                listening.send(listener.local_addr().unwrap().port()).unwrap();
                loop {
                    let (client, _) = listener.accept().await.unwrap();
                    let server = TcpStream::connect(&target).await.unwrap();
                    let silent = Arc::new(AtomicBool::new(false));
                    known.lock().unwrap().push(Arc::clone(&silent));
                    let (from_client, to_client) = client.into_split();
                    let (from_server, to_server) = server.into_split();
                    tokio::spawn(copy(from_client, to_server, Arc::clone(&silent), Some(Arc::clone(&trapped))));
                    tokio::spawn(copy(from_server, to_client, silent, None));
                }
            });
        });
        database.url = database.url.replace(&address, &format!("127.0.0.1:{}", port.recv().unwrap()));
        (database, Host { connections, trap })
    }

    /// Silences only the connection that next sends a statement holding `text`, before it arrives.
    pub fn silence_sender_of(&self, text: &'static str) {
        *self.trap.lock().unwrap() = Some(text);
    }

    /// Whether that statement has been sent.
    pub fn silenced_the_sender(&self) -> bool {
        self.trap.lock().unwrap().is_none()
    }

    /// Silences every open connection and ends the product's sessions, so nothing they had not
    /// committed lands. A test that holds a lock to keep a statement in flight lets go of it
    /// afterwards.
    pub async fn vanish(&self, database: &Database) {
        self.connections.lock().unwrap().iter().for_each(|silent| silent.store(true, Ordering::SeqCst));
        // By name and age, because a container's port mapping hides which connection a session is.
        let ended: Vec<i32> = sqlx::query_scalar(
            // Found first and ended after, or Postgres may end the test's own session before it reads its name.
            "WITH product AS MATERIALIZED (SELECT pid FROM pg_stat_activity
                                            WHERE datname = current_database() AND application_name = 'downbeat')
             SELECT pid FROM product WHERE pg_terminate_backend(pid, 10000)",
        )
        .fetch_all(&database.pool)
        .await
        .unwrap();
        assert!(!ended.is_empty(), "the product had no session");
    }
}

/// Passes bytes on until either side closes, or for a silent connection holds both open for good.
async fn copy(mut from: OwnedReadHalf, mut to: OwnedWriteHalf, silent: Arc<AtomicBool>, trap: Option<Trap>) {
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let read = from.read(&mut buffer).await.unwrap_or(0);
        if let Some(trap) = &trap
            && trap.lock().unwrap().take_if(|text| String::from_utf8_lossy(&buffer[..read]).contains(*text)).is_some()
        {
            silent.store(true, Ordering::SeqCst);
        }
        if silent.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        if read == 0 || to.write_all(&buffer[..read]).await.is_err() {
            return;
        }
    }
}
