//! Cross-platform single-instance guard and activation channel.
//!
//! A small loopback TCP listener is used so a second launch can ask the already
//! running tray instance to show its window before exiting.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

const LOCK_FILE: &str = "instance.lock";
const PORT_FILE: &str = "instance.port";
const ACTIVATE_MESSAGE: &[u8] = b"activate\n";

pub enum InstanceState {
    Primary {
        guard: InstanceGuard,
        listener: TcpListener,
    },
    Forwarded,
}

pub struct InstanceGuard {
    lock_file: File,
    lock_path: PathBuf,
    port_path: PathBuf,
}

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.port_path);
        let _ = std::fs::remove_file(&self.lock_path);
        // Keep the lock file handle alive until after unlinking so another
        // process cannot acquire the path in between.
        let _ = &self.lock_file;
    }
}

fn instance_dir(app_id: &str) -> PathBuf {
    if let Some(runtime) = dirs::runtime_dir() {
        return runtime.join(app_id);
    }
    if let Some(cache) = dirs::cache_dir() {
        return cache.join(app_id);
    }
    std::env::temp_dir().join(app_id)
}

pub fn acquire_instance(app_id: &str) -> io::Result<InstanceState> {
    let dir = instance_dir(app_id);
    std::fs::create_dir_all(&dir)?;
    acquire_instance_at(&dir)
}

pub fn acquire_instance_at(dir: &Path) -> io::Result<InstanceState> {
    std::fs::create_dir_all(dir)?;
    let lock_path = dir.join(LOCK_FILE);
    let port_path = dir.join(PORT_FILE);

    for _ in 0..60 {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)?;

        match file.try_lock() {
            Ok(()) => {
                let listener = TcpListener::bind(("127.0.0.1", 0))?;
                let port = listener.local_addr()?.port();
                let mut port_file = OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .open(&port_path)?;
                writeln!(port_file, "{port}")?;
                port_file.flush()?;
                return Ok(InstanceState::Primary {
                    guard: InstanceGuard {
                        lock_file: file,
                        lock_path,
                        port_path,
                    },
                    listener,
                });
            }
            Err(_) => {
                if let Some(port) = read_port(&port_path)
                    && send_activate(port)
                {
                    return Ok(InstanceState::Forwarded);
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }

    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        "Unable to contact the running instance or acquire the single-instance lock",
    ))
}

fn read_port(path: &Path) -> Option<u16> {
    let mut file = File::open(path).ok()?;
    let mut text = String::new();
    file.read_to_string(&mut text).ok()?;
    text.lines().next()?.trim().parse().ok().filter(|p| *p != 0)
}

fn send_activate(port: u16) -> bool {
    let address = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let Ok(mut stream) = TcpStream::connect_timeout(&address, Duration::from_millis(250)) else {
        return false;
    };
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    if stream.write_all(ACTIVATE_MESSAGE).is_err() || stream.flush().is_err() {
        return false;
    }
    let mut reply = [0u8; 16];
    let _ = stream.read(&mut reply);
    true
}

/// Spawns a detached listener thread; `on_activate` runs for every activation request.
pub fn spawn_activation_listener<F>(listener: TcpListener, on_activate: F)
where
    F: Fn() + Send + Sync + 'static,
{
    let callback = Arc::new(on_activate);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else {
                continue;
            };
            let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
            let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
            let mut buf = [0u8; 32];
            let read = stream.read(&mut buf).unwrap_or(0);
            let request = &buf[..read];
            if request.starts_with(b"activate") {
                callback();
                let _ = stream.write_all(b"ok\n");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn second_launch_forwards_to_primary_and_releases_cleanly() {
        let dir = std::env::temp_dir().join(format!("pi-instance-test-{}", uuid::Uuid::new_v4()));
        let (guard, listener) = match acquire_instance_at(&dir).unwrap() {
            InstanceState::Primary { guard, listener } => (guard, listener),
            InstanceState::Forwarded => panic!("first instance should be primary"),
        };
        let received = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let received_c = received.clone();
        spawn_activation_listener(listener, move || {
            received_c.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        match acquire_instance_at(&dir).unwrap() {
            InstanceState::Forwarded => {}
            InstanceState::Primary { .. } => panic!("second instance should forward"),
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while !received.load(std::sync::atomic::Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(received.load(std::sync::atomic::Ordering::SeqCst));
        drop(guard);
        assert!(matches!(
            acquire_instance_at(&dir).unwrap(),
            InstanceState::Primary { .. }
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
