use std::{
    marker::PhantomData,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};

use bytes::BytesMut;
use dashmap::DashMap;
use serde::{Serialize, de::DeserializeOwned};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{
        TcpStream,
        tcp::{OwnedReadHalf, OwnedWriteHalf},
    },
    sync::{
        mpsc::{self, Receiver as MPSCReceiver, Sender as MPSCSender},
        oneshot::{self, Sender as OneshotSender},
        watch::{self, Receiver as WatchReceiver, Sender as WatchSender},
    },
    task::JoinSet,
    time,
};
use uuid::Uuid;

use crate::{
    common::{parse_rpc_method, parse_uuid, process_payload},
    models::common::RPCNotification,
};

use anyhow::Result as AResult;

/// UUIDOfRequest: ReqBytesSender
type ReqMap = DashMap<Uuid, OneshotSender<Vec<u8>>>;
/// MethodName: (SubscriptionUUID, ReqBytesSender)
type SubsMap = DashMap<String, Vec<(Uuid, MPSCSender<Vec<u8>>)>>;

#[derive(Clone, Copy, Debug)]
pub enum ConnectionStatus {
    Connecting(usize),
    Disconnected,
    Connected,
}

#[derive(Clone, Debug)]
struct ConnectionSharedState {
    status: ConnectionStatus,
    status_subscribers: Vec<MPSCSender<ConnectionStatus>>,
}

#[derive(Debug)]
struct ClientConnectionInner {
    state: Mutex<ConnectionSharedState>,
    outcome_sender: MPSCSender<TCPTraffic>,

    /// Subscription on a specific response
    req_map: ReqMap,

    /// General subscription for an event
    subs_map: SubsMap,
}

#[derive(Clone, Debug)]
pub struct ClientConnection {
    inner: Arc<ClientConnectionInner>,
    tasks: Arc<JoinSet<()>>,
}

type TCPTraffic = (String, Vec<u8>);

pub struct Subscription<T> {
    /// TODO: This is needed only for a clean up in `SubsMap`
    /// after drop of the subscription. Maybe there's a better way?
    uuid: Uuid,
    event: String,

    rx: MPSCReceiver<Vec<u8>>,

    conn: Weak<ClientConnectionInner>,

    _marker: PhantomData<T>,
}

impl<T: DeserializeOwned> Subscription<T> {
    fn new(event: &str, conn: Weak<ClientConnectionInner>) -> (MPSCSender<Vec<u8>>, Self) {
        let (tx, rx) = mpsc::channel(24);

        (
            tx,
            Self {
                uuid: Uuid::new_v4(),
                event: event.into(),
                rx,
                conn,
                _marker: PhantomData,
            },
        )
    }

    pub async fn recv(&mut self) -> Option<T> {
        let data = self.rx.recv().await?;

        match rmp_serde::from_slice::<T>(&data) {
            Ok(data) => Some(data),
            Err(err) => {
                println!("Invalid data: {err:?}");

                None
            }
        }
    }
}

impl<T> Drop for Subscription<T> {
    fn drop(&mut self) {
        let Some(conn) = self.conn.upgrade() else {
            return;
        };

        let Some(mut subscriptions) = conn.subs_map.get_mut(&self.event) else {
            return;
        };

        subscriptions.retain(|(uuid, _)| *uuid != self.uuid);
    }
}

impl ClientConnectionInner {
    async fn setup_tcp_reader_task(
        &self,
        conn_sender: MPSCSender<()>,
        mut reader_recv: MPSCReceiver<OwnedReadHalf>,
    ) {
        let mut reader = None;
        let mut buf = BytesMut::with_capacity(1024);

        loop {
            if reader.is_none() {
                match reader_recv.recv().await {
                    Some(value) => reader = Some(value),
                    None => todo!(),
                }
            }

            // Safety: safe due to check above
            let _reader = reader.as_mut().unwrap();

            if buf.is_empty() {
                tokio::select! {
                    bytes_read = _reader.read_buf(&mut buf) => {
                        // Connection is closed...
                        if bytes_read.unwrap() == 0 {
                            // Notify the parent task
                            if conn_sender.send(()).await.is_err() {
                                todo!();
                            }

                            // ...so we're waiting for a new reader
                            reader = None;

                            buf.clear();
                            self.req_map.clear();
                            self.subs_map.clear();

                            continue;
                        }
                    }
                    new_reader = reader_recv.recv() => {
                        reader = Some(new_reader.expect("todo"));

                        buf.clear();
                        self.req_map.clear();
                        self.subs_map.clear();

                        continue;
                    }
                }
            }

            // TODO: Handle errors properly
            let (method, bytes_read) = parse_rpc_method(&mut buf, _reader).await.expect("TODO");

            let (uuid, bytes_read) = parse_uuid(&mut buf, _reader, bytes_read + 1)
                .await
                .expect("TODO");
            let (payload_bytes, bytes_read) = process_payload(&mut buf, _reader, bytes_read)
                .await
                .expect("TODO");

            if let Some(uuid) = uuid {
                #[allow(clippy::collapsible_if)]
                if let Some((_, sender)) = self.req_map.remove(&uuid) {
                    _ = sender.send(payload_bytes.to_vec());
                }
            }

            if let Some(senders) = self.subs_map.get(&method) {
                for (_, sender) in senders.iter() {
                    _ = sender.send(payload_bytes.to_vec()).await;
                }
            }

            if buf.len() > bytes_read {
                buf = buf.split_off(bytes_read);
            } else {
                buf.clear();
            }
        }
    }

    async fn setup_tcp_writer_task(
        &self,
        conn_sender: MPSCSender<()>,
        mut outcome_recv: MPSCReceiver<TCPTraffic>,
        mut writer_recv: MPSCReceiver<OwnedWriteHalf>,
    ) {
        let mut writer: Option<OwnedWriteHalf> = None;

        loop {
            if writer.is_none() {
                match writer_recv.recv().await {
                    Some(value) => writer = Some(value),
                    None => todo!(),
                }
            }

            // Safety: safe due to the check above
            let _writer = writer.as_mut().unwrap();

            tokio::select! {
                result = outcome_recv.recv() => {
                    let (_, bytes) = result.expect("todo");

                    if let Some(_writer) = writer.as_mut() {
                        // TODO: Implement cancellation on timeout?
                        if _writer.write_all(&bytes).await.is_err() {
                            if conn_sender.send(()).await.is_err() {
                                todo!();
                            }

                            writer = None;
                        }
                    }
                }
                new_writer = writer_recv.recv() => {
                    writer = Some(new_writer.expect("todo"));
                }
            }
        }
    }

    async fn change_status(&self, f: impl FnOnce(ConnectionStatus) -> ConnectionStatus) {
        let state = {
            let mut state = self.state.lock().expect("should not be poisoned");
            state.status = f(state.status);

            state.clone()
        };

        let mut subscriptions = vec![];
        for sub in state.status_subscribers.into_iter() {
            if sub.send(state.status).await.is_ok() {
                subscriptions.push(sub);
            }
        }
        let mut state = self.state.lock().expect("should not be poisoned");
        state.status_subscribers = subscriptions;
    }
}

impl ClientConnection {
    const TIMEOUT_SEC: usize = 4;

    pub fn new(addr: &str) -> Self {
        let req_map: ReqMap = DashMap::new();
        let subs_map: SubsMap = DashMap::new();

        // Channel for outcome traffic
        let (outcome_sender, outcome_recv) = mpsc::channel::<TCPTraffic>(16);

        // Channel to report when the connection is closed
        let (conn_sender, mut conn_recv) = mpsc::channel::<()>(2);

        // Channels to supply a new reader/writer in a case if the connection is closed
        let (reader_sender, reader_recv) = mpsc::channel::<OwnedReadHalf>(1);
        let (writer_sender, writer_recv) = mpsc::channel::<OwnedWriteHalf>(1);

        let connection_inner: Arc<ClientConnectionInner> = Arc::new(ClientConnectionInner {
            state: Mutex::new(ConnectionSharedState {
                status: ConnectionStatus::Connecting(0),
                status_subscribers: vec![],
            }),
            outcome_sender,
            req_map,
            subs_map,
        });

        let mut tasks = JoinSet::new();

        // Spawn a separate task to read data from a TCP socket
        tasks.spawn({
            let conn_sender = conn_sender.clone();
            let connection_inner = connection_inner.clone();

            async move {
                _ = connection_inner
                    .setup_tcp_reader_task(conn_sender, reader_recv)
                    .await;
            }
        });

        // Spawn a task to write data into a TCP socket
        tasks.spawn({
            let connection_inner = connection_inner.clone();

            async move {
                _ = connection_inner
                    .setup_tcp_writer_task(conn_sender, outcome_recv, writer_recv)
                    .await;
            }
        });

        let mut count = 1_usize;

        let _addr = addr.to_string();
        tasks.spawn({
            let connection_inner = connection_inner.clone();

            async move {
                loop {
                    // Try to connect as much as it's needed
                    connection_inner
                        .change_status(|_| ConnectionStatus::Connecting(count))
                        .await;

                    let stream = match TcpStream::connect(&_addr).await {
                        Ok(conn) => {
                            count = 1;
                            conn
                        }
                        Err(_) => {
                            count += 1;
                            time::sleep(Duration::from_secs(Self::TIMEOUT_SEC as u64)).await;

                            continue;
                        }
                    };

                    // Split the stream on reader and writer
                    let (reader, writer) = stream.into_split();
                    reader_sender
                        .send(reader)
                        .await
                        .expect("Reader task shoud not die");

                    writer_sender
                        .send(writer)
                        .await
                        .expect("Writer task shoud not die");

                    connection_inner
                        .change_status(|_| ConnectionStatus::Connected)
                        .await;

                    // When we receive a message, it means the connection is closed
                    conn_recv
                        .recv()
                        .await
                        .expect("Reader/Writer task should not die");

                    connection_inner
                        .change_status(|_| ConnectionStatus::Disconnected)
                        .await;
                }
            }
        });

        ClientConnection {
            inner: connection_inner.clone(),
            tasks: Arc::new(tasks),
        }
    }

    pub fn status_subscribe(&self) -> MPSCReceiver<ConnectionStatus> {
        let (tx, rx) = tokio::sync::mpsc::channel(8);

        let mut state = self.inner.state.lock().expect("should not be poisoned");
        state.status_subscribers.push(tx);

        rx
    }

    pub fn subscribe<Out>(&self) -> Subscription<Out>
    where
        Out: RPCNotification,
    {
        let connection_inner = Arc::downgrade(&self.inner);
        let (sender, subscription) = Subscription::new(Out::key(), connection_inner);

        let uuid = subscription.uuid;
        self.inner
            .subs_map
            .entry(Out::key().into())
            .and_modify({
                let sender = sender.clone();

                move |v| {
                    v.push((uuid, sender));
                }
            })
            .or_insert_with(move || vec![(uuid, sender)]);

        subscription
    }

    pub async fn execute<In, Out>(&self, key: &str, payload: &In) -> AResult<Out>
    where
        In: Serialize,
        Out: DeserializeOwned,
    {
        let key_bytes = key.as_bytes();
        let key_len = u8::try_from(key_bytes.len()).expect("Key is too large");

        let bytes = rmp_serde::to_vec(payload)?;
        let len = u32::try_from(bytes.len()).expect("Payload is too large");

        let mut data = Vec::<u8>::new();
        let uuid = Uuid::new_v4();

        data.push(key_len);
        data.extend_from_slice(key_bytes);

        data.push(true as u8);
        data.extend_from_slice(uuid.as_bytes());
        data.extend_from_slice(&len.to_le_bytes());
        data.extend_from_slice(&bytes);

        // First we setup the listener...
        let (tx, rx) = oneshot::channel();
        self.inner.req_map.insert(uuid, tx);

        // ...then we send the data
        self.inner
            .outcome_sender
            .send((key.into(), data))
            .await
            .expect("Should be alive");

        // Waiting for the response
        // TODO: Add timeout?
        let data = rx.await.expect("Handler should not be dropped");
        self.inner.req_map.remove(&uuid);

        let data = rmp_serde::from_slice::<Out>(&data)?;

        Ok(data)
    }
}
