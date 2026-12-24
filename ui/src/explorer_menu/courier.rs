//! Brings an order to Velocity when it is running, or to the small window that is already open.
use std::{io::ErrorKind, time::Duration};

use anyhow::{ensure, Context, Result};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::windows::named_pipe::{ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions},
    sync::{mpsc, oneshot},
    time::{sleep, timeout},
};

use super::Order;
use crate::integration;

/// An order, and the place to say that it was taken. Dropping that place refuses the order.
pub(crate) type Parcel = (Order, oneshot::Sender<()>);

const LARGEST: usize = 64 << 20;
const BUSY: i32 = 231;

pub(crate) fn address() -> Result<String> {
    Ok(format!("{}-files", integration::endpoint()?))
}

fn door(name: &str, first: bool) -> std::io::Result<NamedPipeServer> {
    ServerOptions::new().reject_remote_clients(true).first_pipe_instance(first).create(name)
}

/// None when somebody took the order. Otherwise this process has to do the work, and others can reach it at the door.
pub(crate) async fn deliver(name: &str, order: &Order) -> Result<Option<NamedPipeServer>> {
    let bytes = serde_json::to_vec(order)?;
    ensure!(bytes.len() <= LARGEST, "Too many files at once");
    timeout(Duration::from_secs(30), async {
        loop {
            match ClientOptions::new().open(name) {
                Ok(pipe) => {
                    // Refused means that the other window is closing.
                    if hand_over(pipe, &bytes).await? {
                        return Ok(None);
                    }
                }
                Err(error) if error.kind() == ErrorKind::NotFound => match door(name, true) {
                    Ok(door) => return Ok(Some(door)),
                    // Another click was faster.
                    Err(error) if error.kind() == ErrorKind::PermissionDenied => {}
                    Err(error) => return Err(error.into()),
                },
                Err(error) if error.raw_os_error() == Some(BUSY) => {}
                Err(error) => return Err(error.into()),
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .context("Velocity is not answering")?
}

async fn hand_over(mut pipe: NamedPipeClient, bytes: &[u8]) -> Result<bool> {
    let owner = integration::verify_peer(&pipe, true)?;
    // Windows only lets a program come to the front when the one in front allows it.
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(owner) };
    let sent = async {
        pipe.write_u32(bytes.len() as u32).await?;
        pipe.write_all(bytes).await?;
        pipe.read_u8().await
    };
    Ok(sent.await.is_ok())
}

/// Takes orders for as long as the app runs. Waits while a small window from before still has the door.
pub(crate) async fn host(name: String, orders: mpsc::UnboundedSender<Parcel>) {
    loop {
        if let Ok(door) = door(&name, true) {
            serve(&name, door, orders.clone()).await;
        }
        sleep(Duration::from_secs(1)).await;
    }
}

pub(crate) async fn serve(name: &str, mut pipe: NamedPipeServer, orders: mpsc::UnboundedSender<Parcel>) {
    while pipe.connect().await.is_ok() {
        let Ok(next) = door(name, false) else { return };
        let mut visitor = std::mem::replace(&mut pipe, next);
        let orders = orders.clone();
        tokio::spawn(async move {
            let order = timeout(Duration::from_secs(12), receive(&mut visitor)).await??;
            let (taken, answer) = oneshot::channel();
            orders.send((order, taken))?;
            answer.await?;
            visitor.write_u8(1).await?;
            visitor.flush().await?;
            // The other side closes after reading the answer.
            let _ = timeout(Duration::from_secs(2), visitor.read_u8()).await;
            Ok::<_, anyhow::Error>(())
        });
    }
}

async fn receive(pipe: &mut NamedPipeServer) -> Result<Order> {
    integration::verify_peer(pipe, false)?;
    let size = pipe.read_u32().await? as usize;
    ensure!(size <= LARGEST, "Request too long");
    let mut bytes = vec![0; size];
    pipe.read_exact(&mut bytes).await?;
    let order: Order = serde_json::from_slice(&bytes)?;
    ensure!(!order.paths.is_empty() && order.paths.iter().all(|path| path.is_absolute()), "Expected absolute paths");
    Ok(order)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::explorer_menu::Verb;

    fn order(name: &str) -> Order {
        Order { verb: Verb::Zip, paths: vec![format!(r"C:\Räume und 空間\{name}").into()] }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn many_clicks_reach_one_window_and_a_closing_one_loses_nothing() {
        let name = format!(r"\\.\pipe\Velocity-test-{}", std::process::id());
        let clicks: Vec<_> = (0..12)
            .map(|index| {
                let name = name.clone();
                tokio::spawn(async move {
                    let order = order(&format!("{index}.txt"));
                    let Some(door) = deliver(&name, &order).await.unwrap() else { return vec![] };
                    let (send, mut orders) = mpsc::unbounded_channel::<Parcel>();
                    let mut got = vec![order.paths[0].clone()];
                    let server = tokio::spawn({ let name = name.clone(); async move { serve(&name, door, send).await } });
                    // Closes in the middle, as a window does when its work is done.
                    for turn in 0.. {
                        let Ok(Some((order, taken))) = timeout(Duration::from_millis(900), orders.recv()).await else { break };
                        if turn == 4 {
                            break;
                        }
                        got.push(order.paths[0].clone());
                        taken.send(()).unwrap();
                        sleep(Duration::from_millis(5)).await;
                    }
                    drop(orders);
                    sleep(Duration::from_millis(60)).await;
                    server.abort();
                    got
                })
            })
            .collect();
        let mut got = Vec::new();
        for click in clicks {
            got.extend(click.await.unwrap());
        }
        got.sort();
        let mut wanted: Vec<_> = (0..12).map(|index| order(&format!("{index}.txt")).paths[0].clone()).collect();
        wanted.sort();
        assert_eq!(got, wanted);
    }
}
