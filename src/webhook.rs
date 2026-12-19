//! Fire-and-forget HTTP calls for custom tiles (see `model::CustomTile`).
//! Runs off the SDL thread; the body is never read, only success/failure.
use crate::model::{CustomTile, TileMethod};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

pub enum Response {
    Done {
        title: String,
        widget: Option<u32>,
        result: Result<(), String>,
    },
}

pub struct Service {
    sender: mpsc::Sender<(CustomTile, Option<u32>)>,
    pub receiver: mpsc::Receiver<Response>,
}

impl Service {
    pub fn new() -> Self {
        let (command_tx, command_rx) = mpsc::channel::<(CustomTile, Option<u32>)>();
        let (response_tx, response_rx) = mpsc::channel::<Response>();
        thread::spawn(move || {
            let agent = agent();
            while let Ok((tile, widget)) = command_rx.recv() {
                let result = send(&agent, &tile);
                let response = Response::Done {
                    title: tile.title,
                    widget,
                    result,
                };
                if response_tx.send(response).is_err() {
                    break;
                }
            }
        });
        Self {
            sender: command_tx,
            receiver: response_rx,
        }
    }

    pub fn send(&self, tile: CustomTile, widget: Option<u32>) {
        // The worker thread only exits if its channel is gone; a dropped
        // send here just means the request is lost, not a crash.
        let _ = self.sender.send((tile, widget));
    }
}

/// The client for tile requests, shared with the companion editor's test button.
pub fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(5)))
        .max_redirects(0)
        .proxy(None)
        .build()
        .new_agent()
}

pub fn send(agent: &ureq::Agent, tile: &CustomTile) -> Result<(), String> {
    match tile.method {
        TileMethod::Get => agent.get(&tile.url).call(),
        TileMethod::Post => agent.post(&tile.url).send_empty(),
    }
    .map(|_| ())
    .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
    };

    #[test]
    fn widget_action_reports_its_widget_after_one_post() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            conn.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut reader = BufReader::new(&mut conn);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert_eq!(line, "POST /action HTTP/1.1\r\n");
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
            }
            conn.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                .unwrap();
        });
        let service = Service::new();
        service.send(
            CustomTile {
                url: format!("http://{addr}/action"),
                method: TileMethod::Post,
                ..Default::default()
            },
            Some(7),
        );
        assert!(matches!(
            service.receiver.recv_timeout(Duration::from_secs(5)),
            Ok(Response::Done {
                widget: Some(7),
                result: Ok(()),
                ..
            })
        ));
        server.join().unwrap();
    }
}
