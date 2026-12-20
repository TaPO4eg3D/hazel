#[cfg(target_os = "linux")]
use std::path::Path;
use std::{
    net::{SocketAddr, UdpSocket},
    sync::{Arc, Mutex, atomic::Ordering},
    thread,
    time::{Duration, Instant},
};

use bytes::{Bytes, BytesMut};
use capture::{
    CaptureNotifier, WaitResult,
    audio::{
        self, DEFAULT_BIT_RATE, DeviceRegistry,
        capture::{AudioCapture, AudioCaptureController},
        noise::RNNoiseState,
        playback::{
            AudioPlaybackController, AudioPlaybackPacketInput, PlaybackFromUIMessage,
            PlaybackOutputState, PlaybackToUIMessage,
        },
    },
};
use tokio::sync::broadcast;

#[cfg(target_os = "linux")]
use capture::video::{
    self,
    frames::{FrameRecv, FrameSender},
    linux::{ActiveVideoStream, file::FileVideoStreamMode},
    playback::{DecodingWorkerCommand, VideoPlaybackController},
};

use crossbeam::channel;

use reed_solomon_simd::ReedSolomonEncoder;
use ringbuf::traits::Consumer as _;
use rpc::models::{markers::UserId, voice_channels::VideoSessionParams};
use streaming_common::{
    BorrowedEncodedVideoFrameChunk, EncodedAudioPacket, Ping, StreamPacketHeader, UDPPacket,
    UDPPayloadType, to_udp_packet_bytes,
};

use crate::components::connection_state::NoiseReductionAlgorithm;

type UDPAddr = Arc<Mutex<Option<(UserId, SocketAddr)>>>;

#[derive(Clone)]
pub enum StreamingToUIMessage {
    IsTalking(bool),
    Latency(u32),
}

#[derive(Clone)]
enum StreamingFromUIMessage {
    VolumeModifier(f32),
    TransmitVolume(f32),
    NoiseReduction(NoiseReductionAlgorithm),
}

/// Shared state between Sender and Reciever
struct StreamingSharedState {
    last_ping: Mutex<Instant>,
}

impl StreamingSharedState {
    fn new() -> Self {
        Self {
            last_ping: Mutex::new(Instant::now()),
        }
    }
}

#[cfg(target_os = "linux")]
type SharedStartedScreencast = Arc<Mutex<Option<ActiveVideoStream>>>;

#[cfg(target_os = "linux")]
struct ScreenStreamingData {
    seq: u64,
    screencast: SharedStartedScreencast,
}

#[cfg(target_os = "linux")]
impl ScreenStreamingData {
    fn new(screencast: SharedStartedScreencast) -> Self {
        Self { seq: 0, screencast }
    }
}

struct AudioStreamingState {
    seq: u64,

    voice_active: bool,

    last_vad: Instant,
    last_send: Instant,

    denoiser_state: DenoiserState,
    capture: AudioCapture,

    transmit_volume: f32,
    volume_modifier: f32,

    noise_algorithm: NoiseReductionAlgorithm,
}

impl AudioStreamingState {
    fn new(capture: AudioCapture) -> Self {
        Self {
            seq: 0,

            voice_active: false,

            last_vad: Instant::now(),
            last_send: Instant::now(),

            capture,

            transmit_volume: 0.010,
            volume_modifier: 1.0,

            denoiser_state: DenoiserState::Disabled,
            noise_algorithm: NoiseReductionAlgorithm::RNNoise,
        }
    }
}

#[expect(clippy::large_enum_variant)]
enum DenoiserState {
    Disabled,
    RNNoise(RNNoiseState),
}

impl DenoiserState {
    fn apply_denoiser(&mut self, input: &mut [f32]) -> usize {
        match self {
            DenoiserState::Disabled => input.len(),
            DenoiserState::RNNoise(state) => {
                state.process(input);

                let mut count = 0;
                for sample in input.iter_mut() {
                    if let Some(value) = state.output_queue.pop_front() {
                        count += 1;

                        *sample = value;
                    } else {
                        return count;
                    }
                }

                count
            }
        }
    }
}

struct PacketSender {
    buf: BytesMut,
    notifier: CaptureNotifier,

    shared: Arc<StreamingSharedState>,

    audio: AudioStreamingState,
    #[cfg(target_os = "linux")]
    screen: ScreenStreamingData,

    /// Last time we've sent a packet (of any kind)
    last_send: Instant,

    to_ui_tx: tokio::sync::broadcast::Sender<StreamingToUIMessage>,
    from_ui_rx: tokio::sync::mpsc::Receiver<StreamingFromUIMessage>,

    addr: UDPAddr,
    socket: Arc<UdpSocket>,
}

impl PacketSender {
    /// Marker packets keep jitter buffer adjusted even
    /// when the user does not say anything
    fn send_audio_marker(&mut self) {
        let now = Instant::now();
        if (now - self.audio.last_send) < Duration::from_millis(20) {
            return;
        }

        if let Some((user_id, addr)) = *self.addr.lock().unwrap() {
            self.buf.clear();

            let mut packet = EncodedAudioPacket::marker();
            packet.seq = self.audio.seq;

            to_udp_packet_bytes(&mut self.buf, user_id.value, &packet);

            self.audio.seq += 1;

            self.last_send = now;
            self.audio.last_send = now;

            _ = self.socket.send_to(&self.buf, addr);
        }
    }

    /// Ping message to periodically measure latency
    fn send_ping(&mut self) {
        let now = Instant::now();

        if let Ok(mut last_ping) = self.shared.last_ping.lock() {
            if (now - *last_ping) <= Duration::from_secs(2) {
                return;
            }

            *last_ping = now;

            if let Some((user_id, addr)) = *self.addr.lock().unwrap() {
                self.buf.clear();

                to_udp_packet_bytes(&mut self.buf, user_id.value, &Ping);

                self.last_send = Instant::now();
                _ = self.socket.send_to(&self.buf, addr);
            }
        }
    }

    fn increase_volume(&self, input: &mut [f32]) {
        input
            .iter_mut()
            .for_each(|s| *s *= self.audio.volume_modifier);
    }

    fn apply_denoiser(&mut self, input: &mut [f32]) -> usize {
        match self.audio.noise_algorithm {
            NoiseReductionAlgorithm::Disabled => {
                self.audio.denoiser_state = DenoiserState::Disabled;
            }
            NoiseReductionAlgorithm::RNNoise | NoiseReductionAlgorithm::DeepFilterNet => {
                if !matches!(self.audio.denoiser_state, DenoiserState::RNNoise(_)) {
                    self.audio.denoiser_state = DenoiserState::RNNoise(RNNoiseState::new());
                }
            }
        }

        self.audio.denoiser_state.apply_denoiser(input)
    }

    fn is_voice_activity_detected(&self, input: &[f32]) -> bool {
        let max_volume = *(input
            .iter()
            .max_by(|a, b| a.total_cmp(b))
            .expect("Input buffer should not be empty"));

        max_volume >= self.audio.transmit_volume
    }

    fn is_silence(&self) -> bool {
        // To not cut the sound off too sharply
        self.audio.last_vad.elapsed() > Duration::from_millis(400)
    }

    fn set_voice_active(&mut self, value: bool) {
        if value != self.audio.voice_active {
            self.audio.voice_active = value;
            _ = self.to_ui_tx.send(StreamingToUIMessage::IsTalking(value));
        }
    }

    fn process_audio_samples(&mut self) {
        let mut input_buffer = [0_f32; DEFAULT_BIT_RATE];

        let mut count = self
            .audio
            .capture
            .samples_buffer
            .pop_slice(&mut input_buffer);

        if count > 0 {
            count = self.apply_denoiser(&mut input_buffer[..count]);

            // Denoiser is not ready yet
            if count == 0 {
                return;
            }

            self.increase_volume(&mut input_buffer[..count]);
            if self.is_voice_activity_detected(&input_buffer[..count]) {
                self.audio.last_vad = Instant::now();
            }

            if !self.is_silence() {
                self.set_voice_active(true);
                self.audio.capture.encoder.encode(&input_buffer[..count]);
            } else if self.audio.voice_active {
                self.set_voice_active(false);
                self.audio.capture.encoder.reset();
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[hotpath::measure]
    fn try_send_frame(
        &mut self,
        user_id: UserId,
        addr: SocketAddr,
        shard_len: usize,
        packet_loss: f32,
    ) -> bool {
        let mut screencast = self.screen.screencast.lock().unwrap();
        let Some(screencast) = screencast.as_mut() else {
            return false;
        };

        let mut sent_frame = false;
        let frame_pool = screencast.get_frame_pool();

        while let Some(mut frame) = frame_pool.try_get_frame() {
            sent_frame = true;

            let data_shards_len = ((frame.len() as f32) / shard_len as f32).ceil() as usize;
            let rec_shards_len =
                ((packet_loss / (1. - packet_loss)) * data_shards_len as f32).ceil() as usize;

            let data_size = frame.len();
            let padding = (data_shards_len * shard_len) - frame.len();

            frame.extend(std::iter::repeat_n(0, padding));

            // TODO: Fork this library? It allocates memory on every invocation,
            // this kinda defeats the purpose of the dedicated frame pool
            let mut encoder = ReedSolomonEncoder::new(data_shards_len, rec_shards_len, shard_len)
                .expect("Failed to initialize Reed Solomon Encoder");

            frame.chunks_exact(shard_len).for_each(|chunk| {
                encoder
                    .add_original_shard(chunk)
                    .expect("All preparations done above, should not fail");
            });

            let encoded = encoder.encode().expect("Should not fail");

            let frame_chunks = frame
                .chunks_exact(shard_len)
                .chain(encoded.recovery_iter())
                .enumerate()
                .map(|(i, chunk)| BorrowedEncodedVideoFrameChunk {
                    header: StreamPacketHeader {
                        seq: self.screen.seq,
                        shard: i as u16,
                        data_shards: data_shards_len as u16,
                        shard_size: shard_len as u16,
                        recovery_shards: rec_shards_len as u16,
                        data_size: data_size as u64,
                    },
                    data: chunk,
                });

            // Rate limit to roughly 1Gbit/sec
            const RATE_BYTES_PER_SEC: f64 = 125_000_000.;

            let packets_per_second = RATE_BYTES_PER_SEC / shard_len as f64;
            let throttle = Duration::from_secs_f64(1. / packets_per_second);

            for frame_chunk in frame_chunks {
                self.buf.clear();
                to_udp_packet_bytes(&mut self.buf, user_id.value, &frame_chunk);

                _ = self.socket.send_to(&self.buf, addr);
                self.last_send = Instant::now();

                thread::sleep(throttle);
            }

            self.screen.seq += 1;
        }

        sent_frame
    }

    #[cfg(target_os = "linux")]
    fn process_video_frame(&mut self) {
        let Some((user_id, addr)) = *self.addr.lock().unwrap() else {
            return;
        };

        // TODO: Should be comming from the server (VideoSessionParams)
        self.try_send_frame(user_id, addr, 1280, 0.2);
    }

    fn run(mut self) {
        loop {
            let mut timer = Some(Duration::from_millis(20));
            if self.addr.lock().unwrap().is_some() && !self.audio.voice_active {
                let now = Instant::now();
                let diff = now - self.audio.last_send;

                timer = if diff >= Duration::from_millis(20) {
                    None
                } else {
                    Some(Duration::from_millis(20) - diff)
                };
            }

            let result = self.notifier.wait(timer);

            while let Ok(msg) = self.from_ui_rx.try_recv() {
                match msg {
                    StreamingFromUIMessage::NoiseReduction(algorithm) => {
                        self.audio.noise_algorithm = algorithm;
                    }
                    StreamingFromUIMessage::TransmitVolume(value) => {
                        self.audio.transmit_volume = value;
                    }
                    StreamingFromUIMessage::VolumeModifier(value) => {
                        self.audio.volume_modifier = value;
                    }
                }
            }

            if let WaitResult::Ready(state) = result {
                if state.is_audio_ready {
                    let capture_enabled = self.audio.capture.is_enabled.load(Ordering::Relaxed);

                    if capture_enabled {
                        self.process_audio_samples();
                    } else {
                        self.set_voice_active(false);
                    }
                }

                #[cfg(target_os = "linux")]
                if state.is_screen_ready {
                    self.process_video_frame();
                }
            }

            let now = Instant::now();
            while let Some(mut packet) = self.audio.capture.encoder.pop_packet() {
                if self.audio.voice_active
                    && let Some((user_id, addr)) = *self.addr.lock().unwrap()
                {
                    self.buf.clear();

                    packet.seq = self.audio.seq;
                    to_udp_packet_bytes(&mut self.buf, user_id.value, &packet);

                    self.audio.seq += 1;

                    self.last_send = now;
                    self.audio.last_send = now;

                    _ = self.socket.send_to(&self.buf, addr);
                }
            }

            self.set_voice_active(self.audio.voice_active);
            if !self.audio.voice_active {
                self.send_audio_marker();
            }

            self.send_ping();
        }
    }
}

fn spawn_receiver(
    socket: Arc<UdpSocket>,
    #[cfg(target_os = "linux")] mut video_controller: VideoPlaybackController,
    to_ui_tx: broadcast::Sender<StreamingToUIMessage>,
    shared_state: Arc<StreamingSharedState>,
    mut audio_packet_input: AudioPlaybackPacketInput,
) {
    const BUF_SIZE: usize = 4096;
    let mut buf = BytesMut::with_capacity(BUF_SIZE);

    loop {
        buf.resize(BUF_SIZE, 0);

        if let Ok(len) = socket.recv(&mut buf[..]) {
            buf.truncate(len);

            let mut buf: Bytes = buf.split().into();

            if let Ok(packet) = UDPPacket::parse(&mut buf) {
                let user_id = packet.user_id;

                match packet.payload {
                    UDPPayloadType::Pong(_) => {
                        if let Ok(mut last_ping) = shared_state.last_ping.lock() {
                            let now = Instant::now();
                            let latency = (now - *last_ping).as_millis() as u32;

                            *last_ping = now;
                            _ = to_ui_tx.send(StreamingToUIMessage::Latency(latency));
                        }
                    }
                    UDPPayloadType::Audio(audio_bytes) => {
                        let mut audio_packet = EncodedAudioPacket::default();

                        if audio_bytes.parse(&mut audio_packet).is_ok() {
                            audio_packet_input.send(user_id, Instant::now(), audio_packet);
                        }
                    }
                    UDPPayloadType::Video(chunk_bytes) => {
                        #[cfg(target_os = "linux")]
                        video_controller.process_frame(UserId::new(user_id), chunk_bytes);
                    }
                    _ => todo!(),
                }
            }
        }
    }
}

// Managed state for both audio and video streaming
pub struct StreamingState {
    stream_addr: UDPAddr,

    capture_notifier: CaptureNotifier,

    #[cfg(target_os = "linux")]
    active_screencast: SharedStartedScreencast,

    audio_capture: AudioCaptureController,
    audio_playback: AudioPlaybackController,

    #[cfg(target_os = "linux")]
    video_command_tx: channel::Sender<DecodingWorkerCommand>,

    audio_packet_command_tx: tokio::sync::mpsc::Sender<PlaybackFromUIMessage>,
    audio_playback_output_state: PlaybackOutputState,

    /// Registry to query devices for audio I/O
    audio_device_registry: DeviceRegistry,

    /// Recieve message from playback thread ([`Self::subscribe_to_playback_updates`])
    playback_to_ui_tx: tokio::sync::broadcast::Sender<PlaybackToUIMessage>,

    /// Recieve message from networking threads ([`Self::subscribe_to_streaming_updates`])
    streaming_to_ui_tx: tokio::sync::broadcast::Sender<StreamingToUIMessage>,
    /// Send messages to networking threads
    streaming_from_ui_tx: tokio::sync::mpsc::Sender<StreamingFromUIMessage>,
}

impl StreamingState {
    #[expect(clippy::new_without_default)]
    pub fn new() -> Self {
        let stream_addr: UDPAddr = Arc::new(Mutex::new(None));

        let capture_notifier = CaptureNotifier::new();

        let socket = Arc::new(UdpSocket::bind("0.0.0.0:0").unwrap());
        let (audio_capture, mut audio_playback, audio_device_registry) =
            audio::init(capture_notifier.clone());

        let shared_state = Arc::new(StreamingSharedState::new());

        let mut audio_packet_input = audio_playback.packet_input.take().unwrap();
        let playback_to_ui_tx = audio_packet_input.to_ui_tx.take().unwrap();

        let audio_packet_tx = audio_packet_input.from_ui_tx.clone();
        let audio_packet_output_state = audio_packet_input.output_state.clone();

        let audio_capture_controller = audio_capture.get_controller();

        let (streaming_to_ui_tx, _) = tokio::sync::broadcast::channel::<StreamingToUIMessage>(16);
        let (streaming_from_ui_tx, from_ui_rx) =
            tokio::sync::mpsc::channel::<StreamingFromUIMessage>(16);

        #[cfg(target_os = "linux")]
        let active_screencast = Arc::new(Mutex::new(None));

        #[cfg(target_os = "linux")]
        let video_playback = video::playback::init();
        #[cfg(target_os = "linux")]
        let video_command_tx = video_playback.get_command_tx();

        thread::Builder::new()
            .name("udp-sender".into())
            .spawn({
                let addr = stream_addr.clone();
                let socket = socket.clone();
                let shared_state = shared_state.clone();
                let capture_notifier = capture_notifier.clone();
                let to_ui_tx = streaming_to_ui_tx.clone();

                #[cfg(target_os = "linux")]
                let active_screencast = active_screencast.clone();

                move || {
                    let sender = PacketSender {
                        buf: BytesMut::new(),
                        last_send: Instant::now(),

                        notifier: capture_notifier,
                        shared: shared_state,

                        audio: AudioStreamingState::new(audio_capture),

                        #[cfg(target_os = "linux")]
                        screen: ScreenStreamingData::new(active_screencast),

                        to_ui_tx,
                        from_ui_rx,

                        addr,
                        socket,
                    };

                    sender.run();
                }
            })
            .unwrap();

        thread::Builder::new()
            .name("udp-receiver".into())
            .spawn({
                let socket = socket.clone();
                let shared_state = shared_state.clone();

                let streaming_to_ui_tx = streaming_to_ui_tx.clone();

                move || {
                    cfg_select! {
                        target_os = "linux" => spawn_receiver(
                            socket,
                            video_playback,
                            streaming_to_ui_tx,
                            shared_state,
                            audio_packet_input
                        ),
                        _ => spawn_receiver(
                            socket,
                            streaming_to_ui_tx,
                            shared_state,
                            audio_packet_input
                        ),
                    }
                }
            })
            .unwrap();

        StreamingState {
            #[cfg(target_os = "linux")]
            active_screencast,
            capture_notifier,
            audio_capture: audio_capture_controller,
            audio_playback: audio_playback.controller,
            audio_packet_command_tx: audio_packet_tx,
            audio_playback_output_state: audio_packet_output_state,
            playback_to_ui_tx,
            streaming_to_ui_tx,
            streaming_from_ui_tx,
            #[cfg(target_os = "linux")]
            video_command_tx,
            stream_addr,
            audio_device_registry,
        }
    }

    pub fn connect(&self, user_id: UserId, addr: SocketAddr) {
        let mut state = self.stream_addr.lock().unwrap();
        *state = Some((user_id, addr));

        // TODO: Extremelly bad solution, fix ASAP.
        // We have to properly ensure we're established a UDP connection
        // + reflect the status of connection in UI
        self.capture_notifier.notify_ping();
    }

    pub fn disconnect(&self) {
        let mut state = self.stream_addr.lock().unwrap();
        *state = None;
    }
}

/// ==========================
/// Streaming Events functions
/// ==========================
impl StreamingState {
    pub fn subscribe_to_playback_updates(&self) -> broadcast::Receiver<PlaybackToUIMessage> {
        self.playback_to_ui_tx.subscribe()
    }

    pub fn subscribe_to_streaming_updates(&self) -> broadcast::Receiver<StreamingToUIMessage> {
        self.streaming_to_ui_tx.subscribe()
    }
}

/// ==========================
/// Video streaming functions
/// ==========================
impl StreamingState {
    #[cfg(target_os = "linux")]
    pub async fn start_screencast(&self, framerate: f64) -> Option<FrameRecv<gpui_kit::DMABuffer>> {
        let notifier = self.capture_notifier.clone();

        let (cast, preview) =
            capture::video::linux::screengrab::init_screencast(framerate, notifier)
                .await
                .ok()?;

        let mut active_screencast = self.active_screencast.lock().unwrap();
        *active_screencast = Some(cast);

        Some(preview)
    }

    #[cfg(target_os = "linux")]
    pub async fn start_screencast_from_file(
        &self,
        default_mode: FileVideoStreamMode,
        file_path: impl AsRef<Path>,
    ) -> Option<FrameRecv<gpui_kit::DMABuffer>> {
        let notifier = self.capture_notifier.clone();

        let (cast, preview) =
            capture::video::linux::file::init_screencast(file_path, default_mode, notifier)
                .await
                .ok()?;

        let mut active_screencast = self.active_screencast.lock().unwrap();
        *active_screencast = Some(cast);

        Some(preview)
    }

    #[cfg(target_os = "linux")]
    pub fn set_file_stream_mode(&self, mode: FileVideoStreamMode) {
        if let Some(ActiveVideoStream::File(stream)) = &*self.active_screencast.lock().unwrap() {
            stream.set_mode(mode);
        }
    }

    #[cfg(target_os = "linux")]
    pub fn next_file_stream_frame(&self) {
        if let Some(ActiveVideoStream::File(stream)) = &*self.active_screencast.lock().unwrap() {
            stream.next_frame();
        }
    }

    #[cfg(target_os = "linux")]
    pub async fn stop_screencast(&self) {
        if let Some(cast) = self.active_screencast.lock().unwrap().take() {
            cast.close();
        }
    }

    #[cfg(target_os = "linux")]
    pub fn register_video_stream(
        &self,
        user_id: UserId,
        frame_tx: FrameSender<gpui_kit::DMABuffer>,
        params: VideoSessionParams,
    ) {
        _ = self
            .video_command_tx
            .send(DecodingWorkerCommand::AddClient((
                user_id, frame_tx, params,
            )));
    }

    #[cfg(target_os = "linux")]
    pub fn unregister_video_stream(&self, user_id: UserId) {
        _ = self
            .video_command_tx
            .send(DecodingWorkerCommand::RemoveClient(user_id));
    }
}

/// ==========================
/// Voice streaming functions
/// ==========================
impl StreamingState {
    pub async fn set_noise_reduction(&self, noise_reduction: NoiseReductionAlgorithm) {
        _ = self
            .streaming_from_ui_tx
            .send(StreamingFromUIMessage::NoiseReduction(noise_reduction))
            .await;
    }

    pub async fn set_input_volume_modifier(&self, value: f32) {
        _ = self
            .streaming_from_ui_tx
            .send(StreamingFromUIMessage::VolumeModifier(value))
            .await;
    }

    pub fn set_output_volume_modifier(&self, value: f32) {
        self.audio_playback_output_state
            .volume
            .store(value, Ordering::Relaxed);
    }

    pub async fn set_voice_members(&self, users: Vec<i32>) {
        _ = self
            .audio_packet_command_tx
            .send(PlaybackFromUIMessage::SetClients(users))
            .await
    }

    pub async fn add_voice_member(&self, user_id: UserId) {
        _ = self
            .audio_packet_command_tx
            .send(PlaybackFromUIMessage::AddClient(user_id.value))
            .await
    }

    pub async fn remove_voice_member(&self, user_id: UserId) {
        _ = self
            .audio_packet_command_tx
            .send(PlaybackFromUIMessage::RemoveClient(user_id.value))
            .await
    }

    pub async fn set_member_volume(&self, user_id: UserId, value: f32) {
        _ = self
            .audio_packet_command_tx
            .send(PlaybackFromUIMessage::ChangeVolume((user_id.value, value)))
            .await
    }

    pub fn get_playback_controller(&self) -> AudioPlaybackController {
        self.audio_playback.clone()
    }

    pub fn get_device_registry(&self) -> DeviceRegistry {
        self.audio_device_registry.clone()
    }

    pub fn get_capture_controller(&self) -> AudioCaptureController {
        self.audio_capture.clone()
    }
}
