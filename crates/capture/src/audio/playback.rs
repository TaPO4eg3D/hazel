use std::{
    collections::{BTreeMap, HashMap},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use atomic_float::AtomicF32;
use ringbuf::{
    HeapCons, HeapProd, HeapRb,
    traits::{Consumer as _, Producer as _, Split as _},
};
use streaming_common::EncodedAudioPacket;
use tokio::sync::{broadcast, mpsc};

use crate::audio::{
    AudioLoopCommand, DEFAULT_CHANNELS, DEFAULT_RATE, PlatformLoopController, decode::AudioDecoder,
};

const SAMPLES_BUFFER: usize = (DEFAULT_RATE * DEFAULT_CHANNELS) as usize;

struct JitterBuffer {
    decoder: AudioDecoder,

    packets_buffer: BTreeMap<u64, (Instant, EncodedAudioPacket)>,
    samples_buffer: heapless::Deque<f32, SAMPLES_BUFFER>,

    closed_at_seq: Option<u64>,
    // SEQ of the next expected packet
    next_playout_seq: Option<u64>,

    target_delay_ms: f64,

    min_delay_ms: f64,
    max_delay_ms: f64,

    jitter_estimate_ms: f64,

    /// Smoothing factor for jitter estimation (0.0 - 1.0)
    alpha: f64,

    last_ts: Option<u64>,
    last_arrival: Option<Instant>,

    // How many times had to generate PLC in a row
    misses: u32,
}

impl JitterBuffer {
    fn new() -> Self {
        Self {
            decoder: AudioDecoder::new(),
            packets_buffer: BTreeMap::new(),
            samples_buffer: heapless::Deque::new(),
            closed_at_seq: None,
            next_playout_seq: None,
            target_delay_ms: 20.,
            // TODO: Make the min_delay lower and implement more
            // sofisticated packet loss analysis
            min_delay_ms: 20.,
            max_delay_ms: 200.,
            jitter_estimate_ms: 0.0,
            alpha: 0.05,
            last_arrival: None,
            last_ts: None,
            misses: 0,
        }
    }

    fn push_packet(&mut self, arrival_ts: Instant, packet: EncodedAudioPacket) {
        // Those are late packets
        if let Some(seq) = self.closed_at_seq
            && packet.seq <= seq
        {
            return;
        }

        // We already played this packet
        if let Some(seq) = self.next_playout_seq
            && packet.seq < seq
        {
            return;
        }

        self.update_jitter(arrival_ts, &packet);
        self.adapt_target_delay();

        const MAX_BUFFER_SIZE: usize = 20;
        if self.packets_buffer.len() >= MAX_BUFFER_SIZE
            && let Some(&oldest_seq) = self.packets_buffer.keys().next()
        {
            self.packets_buffer.remove(&oldest_seq);
        }

        self.packets_buffer.insert(packet.seq, (arrival_ts, packet));
    }

    fn close_speech_chunk(&mut self, end_seq: u64) {
        self.misses = 0;
        self.next_playout_seq = None;
        self.closed_at_seq = Some(end_seq);

        self.decoder.reset();
        self.packets_buffer.retain(|&seq, _| seq > end_seq);
    }

    fn update_jitter(&mut self, arrival_ts: Instant, packet: &EncodedAudioPacket) {
        // Opus encodes in chunks of 20ms
        let timestamp = packet.seq * 20;

        if let (Some(last_arrival), Some(last_ts)) = (self.last_arrival, self.last_ts) {
            let arrival_diff_ms = arrival_ts.duration_since(last_arrival).as_secs_f64() * 1000.;

            let ts_diff_ms = timestamp.abs_diff(last_ts) as f64;
            let deviation = (arrival_diff_ms - ts_diff_ms).abs();

            // Exponential moving average
            self.jitter_estimate_ms =
                self.jitter_estimate_ms * (1.0 - self.alpha) + deviation * self.alpha;
        }

        self.last_arrival = Some(arrival_ts);
        self.last_ts = Some(timestamp);
    }

    fn adapt_target_delay(&mut self) {
        let desired = self.jitter_estimate_ms * 2.0;
        let adjustment_rate = 0.1;

        self.target_delay_ms += (desired - self.target_delay_ms) * adjustment_rate;
        self.target_delay_ms = self
            .target_delay_ms
            .clamp(self.min_delay_ms, self.max_delay_ms);
    }

    fn decode(&mut self) -> bool {
        if self.next_playout_seq.is_none() {
            if let Some((&pts, (arrival_ts, _))) = self
                .packets_buffer
                .iter()
                .find(|(_, (_, packet))| !packet.marker)
            {
                let buffered_ms = arrival_ts.elapsed().as_secs_f64() * 1000.0;

                if buffered_ms < self.target_delay_ms {
                    return false;
                }

                self.packets_buffer.retain(|&seq, _| seq >= pts);
                self.next_playout_seq = Some(pts);
            } else {
                return false;
            }
        }

        let seq = self.next_playout_seq.unwrap();
        if let Some((_, packet)) = self.packets_buffer.remove(&seq) {
            if packet.marker {
                self.close_speech_chunk(seq);
                return false;
            }

            self.misses = 0;
            self.next_playout_seq = Some(seq.wrapping_add(1));

            self.decoder.decode(&packet);
        } else {
            // YABAI!! No data to play...

            let seq = seq.wrapping_add(1);
            self.next_playout_seq = Some(seq);

            // We might have the next packet with FEC
            if let Some((_, packet)) = self.packets_buffer.get(&seq) {
                if packet.marker {
                    self.close_speech_chunk(seq);
                    return false;
                }

                // We don't need to increment `next_playout_seq`
                // this packet is used only for correction
                self.decoder.decode_fec(packet);
            } else {
                // No FEC, trying regular PLC
                self.misses += 1;

                // If have have too much misses it's better to stop trying
                if self.misses > 4 {
                    self.close_speech_chunk(seq.wrapping_sub(1));
                    return false;
                }

                // Packet is missing, ask decoder for PLC
                self.decoder.ask_plc();
            }
        }

        while let Some(decoded_sample) = self.decoder.decoded_samples.pop_front() {
            if self.samples_buffer.push_back(decoded_sample).is_err() {
                println!("Samples buffer overrun!");
            }
        }

        true
    }

    fn pop_slice(&mut self, output: &mut [f32], f: impl Fn(f32, f32) -> f32) -> bool {
        let mut i = 0;

        while i < output.len() {
            if let Some(sample) = self.samples_buffer.pop_front() {
                output[i] = f(output[i], sample);
                i += 1;

                continue;
            };

            // Return if we failed to decode anything, mixer
            // will take care of it filling missing bits with zeroes
            if !self.decode() {
                break;
            }
        }

        i != 0
    }
}

pub struct AudioStreamingClientState {
    pub user_id: i32,

    jitter_buffer: Box<JitterBuffer>,

    volume: f32,
    is_talking: bool,
}

impl AudioStreamingClientState {
    pub fn new(user_id: i32) -> Self {
        Self {
            user_id,
            jitter_buffer: Box::new(JitterBuffer::new()),

            volume: 1.,
            is_talking: false,
        }
    }
}

#[derive(Clone)]
pub enum PlaybackFromUIMessage {
    AddClient(i32),
    SetClients(Vec<i32>),
    ChangeVolume((i32, f32)),
    RemoveClient(i32),
}

#[derive(Clone, Copy)]
pub enum PlaybackToUIMessage {
    IsTalking((i32, bool)),
}

pub struct AudioPlaybackPacketInput {
    pub to_ui_tx: Option<broadcast::Sender<PlaybackToUIMessage>>,
    pub from_ui_tx: mpsc::Sender<PlaybackFromUIMessage>,

    pub output_state: PlaybackOutputState,

    packet_buffer: HeapProd<(i32, Instant, EncodedAudioPacket)>,
}

impl AudioPlaybackPacketInput {
    pub fn send(&mut self, user_id: i32, arrival_ts: Instant, packet: EncodedAudioPacket) {
        _ = self.packet_buffer.try_push((user_id, arrival_ts, packet));
    }
}

pub(crate) struct PlaybackPacketOutput {
    active_clients: HashMap<i32, AudioStreamingClientState>,

    to_ui_tx: broadcast::Sender<PlaybackToUIMessage>,
    from_ui_rx: mpsc::Receiver<PlaybackFromUIMessage>,

    packet_buffer: HeapCons<(i32, Instant, EncodedAudioPacket)>,

    output_state: PlaybackOutputState,
}

impl PlaybackPacketOutput {
    fn process_commands(&mut self) {
        while let Ok(msg) = self.from_ui_rx.try_recv() {
            match msg {
                PlaybackFromUIMessage::SetClients(user_ids) => {
                    for &user_id in user_ids.iter() {
                        self.active_clients
                            .entry(user_id)
                            .or_insert(AudioStreamingClientState::new(user_id));
                    }

                    self.active_clients.retain(|key, _| user_ids.contains(key));
                }
                PlaybackFromUIMessage::AddClient(user_id) => {
                    self.active_clients
                        .entry(user_id)
                        .or_insert(AudioStreamingClientState::new(user_id));
                }
                PlaybackFromUIMessage::ChangeVolume((user_id, value)) => {
                    let Some(state) = self.active_clients.get_mut(&user_id) else {
                        continue;
                    };

                    state.volume = value;
                }
                PlaybackFromUIMessage::RemoveClient(user_id) => {
                    self.active_clients.remove(&user_id);
                }
            }
        }
    }

    fn process_packets(&mut self) {
        while let Some((user_id, arrival_ts, packet)) = self.packet_buffer.try_pop() {
            let Some(client_state) = self.active_clients.get_mut(&user_id) else {
                // Probably a late packet. We don't have such user anymore, skipping
                continue;
            };

            client_state.jitter_buffer.push_packet(arrival_ts, packet);
        }
    }

    pub(crate) fn process(&mut self, output: &mut [f32]) {
        self.process_commands();
        self.process_packets();

        output.iter_mut().for_each(|s| *s = 0.);

        for client_state in self.active_clients.values_mut() {
            let played = client_state
                .jitter_buffer
                .pop_slice(output, |old, new| old + (new * client_state.volume));

            if played != client_state.is_talking {
                client_state.is_talking = played;
                _ = self.to_ui_tx.send(PlaybackToUIMessage::IsTalking((
                    client_state.user_id,
                    played,
                )));
            }
        }

        let volume = self.output_state.volume.load(Ordering::Relaxed);
        output.iter_mut().for_each(|s| *s *= volume);
    }
}

#[derive(Clone)]
pub struct PlaybackOutputState {
    pub is_sound_off: Arc<AtomicBool>,
    pub volume: Arc<AtomicF32>,
}

impl Default for PlaybackOutputState {
    fn default() -> Self {
        Self {
            is_sound_off: Arc::new(AtomicBool::new(false)),
            volume: Arc::new(AtomicF32::new(1.)),
        }
    }
}

#[derive(Clone)]
pub struct AudioPlaybackController {
    loop_controller: PlatformLoopController,
}

impl AudioPlaybackController {
    pub(crate) fn new(loop_controller: PlatformLoopController) -> Self {
        Self { loop_controller }
    }
}

impl AudioPlaybackController {
    pub fn set_enabled(&self, value: bool) {
        _ = self
            .loop_controller
            .send(AudioLoopCommand::SetEnabledPlayback(value));
    }
}

pub struct Playback {
    pub packet_input: Option<AudioPlaybackPacketInput>,
    pub controller: AudioPlaybackController,
}

pub(crate) fn init_packet_processing() -> (AudioPlaybackPacketInput, PlaybackPacketOutput) {
    let ring = HeapRb::new(24);
    let (packet_prod, packet_cons) = ring.split();

    let (to_ui_tx, _) = broadcast::channel(16);
    let (from_ui_tx, from_ui_rx) = mpsc::channel(16);

    let output_state = PlaybackOutputState::default();

    let packet_input = AudioPlaybackPacketInput {
        to_ui_tx: Some(to_ui_tx.clone()),
        from_ui_tx,

        output_state: output_state.clone(),
        packet_buffer: packet_prod,
    };

    let packet_output = PlaybackPacketOutput {
        to_ui_tx,
        from_ui_rx,

        active_clients: HashMap::new(),
        packet_buffer: packet_cons,
        output_state,
    };

    (packet_input, packet_output)
}
