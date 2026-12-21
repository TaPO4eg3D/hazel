use std::{collections::BTreeMap, rc::Rc};

use capture::audio::{AudioDevice, playback::PlaybackToUIMessage};

#[cfg(target_os = "linux")]
use capture::video::frames::{FrameRecv, frame_channel};

use gpui_kit::{
    AnyWindowHandle, App, AppContext, AsyncApp, AsyncWindowContext, Context, Entity, SharedString,
    Subscription, Task, WeakEntity, Window,
    base::slider::{SliderEvent, SliderState, SliderValue},
    component::{WindowExt as _, notification::Notification},
};

#[cfg(target_os = "linux")]
use gpui_kit::DMABuffer;

use rpc::{
    client::{ClientConnection, ConnectionStatus},
    common::Empty,
    models::{
        auth::{GetUserInfo, GetUserPayload, Login, LoginPayload, SessionKey},
        common::RPCMethod as _,
        markers::{UserId, VoiceChannelId},
        users::{Disconnect, GetConnectedUsers, UserConnectionUpdate, UserConnectionUpdateMessage},
        voice_channels::{
            GetVoiceChannels, JoinScreenCast, JoinScreenCastRequest, JoinVoiceChannel,
            JoinVoiceChannelPayload, LeaveScreenCast, LeaveScreenCastRequest, LeaveVoiceChannel,
            RequestIDRFrame, RequestIDRFramePayload, StartScreenCast, StartScreenCastRequest,
            StopScreenCast, UpdateVoiceChannelUserState, VoiceChannelUpdate,
            VoiceChannelUpdateMessage, VoiceChannelUserState,
        },
    },
};

use crate::streaming::{StreamingState, StreamingToUIMessage};

#[derive(Clone)]
pub struct VoiceChannel {
    pub id: VoiceChannelId,
    pub name: SharedString,

    pub members: Entity<BTreeMap<i32, VoiceChannelMember>>,
}

impl VoiceChannel {
    fn insert_if_new<C: AppContext>(&self, member: VoiceChannelMember, cx: &mut C) {
        self.members.update(cx, move |this, _cx| {
            this.entry(member.id.value).or_insert(member);
        });
    }

    fn retain<C: AppContext>(&self, f: impl Fn(&mut VoiceChannelMember) -> bool, cx: &mut C) {
        self.members.update(cx, move |this, _cx| {
            this.retain(|_, member| f(member));
        });
    }

    fn remove<C: AppContext>(&self, id: UserId, cx: &mut C) {
        self.members.update(cx, move |this, _cx| {
            this.remove(&id.value);
        });
    }

    fn contains<C: AppContext>(&self, id: UserId, cx: &mut C) -> bool {
        self.members
            .read_with(cx, |this, _cx| this.contains_key(&id.value))
    }

    fn modify<C: AppContext>(
        &self,
        id: UserId,
        f: impl Fn(&mut VoiceChannelMember) -> bool,
        cx: &mut C,
    ) {
        self.members.update(cx, move |this, cx| {
            let mut modified = false;
            if let Some(member) = this.get_mut(&id.value) {
                modified = f(member);
            }

            if modified {
                cx.notify();
            }
        });
    }
}

#[derive(Clone)]
pub struct VoiceChannelMember {
    pub id: UserId,
    pub name: SharedString,

    pub lost_connection: bool,

    pub state: VoiceChannelUserState,
    pub is_talking: bool,

    pub output_volume: Entity<SliderState>,

    _subscription: Rc<Subscription>,
}

impl VoiceChannelMember {
    pub fn new(
        id: UserId,
        name: SharedString,
        state: VoiceChannelUserState,
        lost_connection: bool,
        cx: &mut Context<ServerConnectionState>,
    ) -> Self {
        let output_volume = cx.new(|_cx| {
            SliderState::new()
                .min(0.)
                .max(200.)
                .step(1.)
                .default_value(100.)
        });

        VoiceChannelMember {
            id,
            name,
            state,

            lost_connection,
            is_talking: false,

            output_volume: output_volume.clone(),

            _subscription: Rc::new(cx.subscribe(&output_volume, {
                move |this, _, ev, cx| {
                    let value = match ev {
                        SliderEvent::Change(SliderValue::Single(value)) => *value,
                        SliderEvent::Release(SliderValue::Single(value)) => *value,
                        _ => return,
                    };

                    let volume = (value / 100.).powf(3.);
                    // TODO: Throttle?
                    cx.spawn({
                        let streaming = this.streaming.clone();

                        async move |_this, _cx| {
                            streaming.set_member_volume(id, volume).await;
                        }
                    })
                    .detach();
                }
            })),
        }
    }
}

#[derive(PartialEq, Clone, Copy)]
pub enum NoiseReductionAlgorithm {
    Disabled = 0,
    RNNoise,
    DeepFilterNet,
}

impl NoiseReductionAlgorithm {
    pub fn id(&self) -> &'static str {
        match self {
            NoiseReductionAlgorithm::Disabled => "disabled",
            NoiseReductionAlgorithm::RNNoise => "rnnoise",
            NoiseReductionAlgorithm::DeepFilterNet => "deepfilternet",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            NoiseReductionAlgorithm::Disabled => "Disabled",
            NoiseReductionAlgorithm::RNNoise => "RNNoise",
            NoiseReductionAlgorithm::DeepFilterNet => "DeepFilterNet",
        }
    }
}

#[derive(Clone)]
pub struct RpcConnectionInfo {
    pub server_address: String,
    pub session_key: SessionKey,
}

#[derive(Clone)]
pub struct ConnectedClient {
    pub name: SharedString,
    pub lost_connection: bool,
}

/// Connection per one dedicated server. Ideally we want to support
/// multiple active connections to different servers
pub struct ServerConnectionState {
    pub rpc: ClientConnection,
    pub connection_status: ConnectionStatus,

    pub user_id: UserId,
    pub rpc_info: RpcConnectionInfo,

    pub streaming: Rc<StreamingState>,

    pub active_voice_channel_id: Option<VoiceChannelId>,
    pub voice_channels: Vec<VoiceChannel>,

    pub connected_clients: BTreeMap<i32, ConnectedClient>,

    pub capture_volume: Entity<SliderState>,
    pub playback_volume: Entity<SliderState>,

    pub is_capture_enabled: bool,
    pub is_playback_enabled: bool,

    pub input_devices: Vec<AudioDevice>,
    pub output_devices: Vec<AudioDevice>,

    pub server_latency: u32,

    noise_reduction: NoiseReductionAlgorithm,

    screencast_preview_task: Option<Task<()>>,
    watching_frame_task: Option<Task<()>>,

    /// In future we will support multiple streams
    /// at the same time. This field is to please API
    active_stream_id: Option<UserId>,

    #[cfg(target_os = "linux")]
    pub preview_frame: Option<DMABuffer>,
    #[cfg(target_os = "linux")]
    pub watching_frame: Option<DMABuffer>,

    _on_app_close: Option<Subscription>,
    _reconnection_task: Option<Task<()>>,
    _tasks: Vec<Task<()>>,
}

impl ServerConnectionState {
    pub fn new(
        user_id: UserId,
        rpc: ClientConnection,
        rpc_info: RpcConnectionInfo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut state = Self {
            user_id,

            rpc: rpc.clone(),
            rpc_info: rpc_info.clone(),

            connection_status: ConnectionStatus::Connected,

            screencast_preview_task: None,
            watching_frame_task: None,

            #[cfg(target_os = "linux")]
            preview_frame: None,
            #[cfg(target_os = "linux")]
            watching_frame: None,

            active_voice_channel_id: None,
            voice_channels: vec![],

            connected_clients: BTreeMap::new(),
            server_latency: 0,

            capture_volume: cx.new(|_| {
                SliderState::new()
                    .min(0.)
                    .max(200.)
                    .default_value(100.)
                    .step(1.)
            }),
            playback_volume: cx.new(|_| {
                SliderState::new()
                    .min(0.)
                    .max(200.)
                    .default_value(100.)
                    .step(1.)
            }),

            input_devices: vec![],
            output_devices: vec![],

            is_playback_enabled: true,
            is_capture_enabled: true,

            active_stream_id: None,

            streaming: Rc::new(StreamingState::new()),
            noise_reduction: NoiseReductionAlgorithm::RNNoise,

            _on_app_close: None,
            _reconnection_task: None,
            _tasks: vec![],
        };

        cx.subscribe(&state.capture_volume, |this, state, _, cx| {
            let state = state.read(cx);

            if let SliderValue::Single(value) = state.value() {
                cx.spawn({
                    let streaming = this.streaming.clone();

                    async move |_this, _cx| {
                        streaming
                            .set_input_volume_modifier((value / 100.).powf(3.))
                            .await;
                    }
                })
                .detach();
            }
        })
        .detach();

        cx.subscribe(&state.playback_volume, |this, state, _, cx| {
            let state = state.read(cx);

            if let SliderValue::Single(value) = state.value() {
                this.streaming
                    .set_output_volume_modifier((value / 100.).powf(3.));
            }
        })
        .detach();

        state._reconnection_task = Some(cx.spawn_in(window, {
            let rpc = rpc.clone();

            async move |this, cx| {
                this.update(cx, |this, cx| this.on_connect(cx)).ok();

                let mut subscription = rpc.status_subscribe();
                while let Some(status) = subscription.recv().await {
                    let window = cx.window_handle();

                    let push_notification =
                        |msg: Notification,
                         window: AnyWindowHandle,
                         cx: &mut AsyncWindowContext| {
                            window
                                .update(cx, |_, window, cx| {
                                    window.push_notification(msg, cx);
                                })
                                .ok();
                        };

                    match status {
                        ConnectionStatus::Disconnected => push_notification(
                            Notification::error("Lost connection to the server. Reconnecting.."),
                            window,
                            cx,
                        ),
                        ConnectionStatus::Connecting(n) => push_notification(
                            Notification::info(format!("Reconnecting: tried {n} times")),
                            window,
                            cx,
                        ),
                        ConnectionStatus::Connected => {
                            let result = Login::execute(
                                &rpc,
                                &LoginPayload {
                                    session_key: rpc_info.session_key.clone(),
                                },
                            )
                            .await;

                            if result.is_err() {
                                push_notification(
                                    Notification::error("Failed to authenticate!"),
                                    window,
                                    cx,
                                );

                                println!(
                                    "TODO: Perform log out when auth failed during re-connection"
                                );
                            }

                            this.update(cx, |this, cx| {
                                this.on_connect(cx);
                            })
                            .ok();

                            push_notification(
                                Notification::success("Connection is re-established"),
                                window,
                                cx,
                            )
                        }
                    }

                    this.update(cx, move |this, cx| {
                        this.connection_status = status;
                        cx.notify();
                    })
                    .ok();
                }
            }
        }));

        state._on_app_close = Some(cx.on_app_quit(|this, _cx| {
            let rpc = this.rpc.clone();

            async move {
                _ = Disconnect::execute(&rpc, &()).await;
            }
        }));

        state
    }

    // Function called on the first connection and on the subsequent
    // reconnections
    fn on_connect(&mut self, cx: &mut Context<Self>) {
        self._tasks.clear();

        // TODO: In theory these two calls can also block the drop
        // of the WorkspaceScreen.
        //
        // Every request to the server should register itself into a some kind
        // of register that will be dropped along with the ServerConnectionState
        cx.spawn(self.fetch_voice_channels()).detach();
        cx.spawn(self.fetch_connected_clients()).detach();

        self._tasks
            .push(cx.spawn(self.watch_voice_channel_updates()));
        self._tasks
            .push(cx.spawn(self.watch_device_registry_updates()));
        self._tasks
            .push(cx.spawn(self.watch_streaming_state_updates()));
        self._tasks
            .push(cx.spawn(self.watch_playback_state_updates()));
        self._tasks
            .push(cx.spawn(self.watch_connected_clients_updates()));

        if let Some(channel_id) = self.get_active_channel().map(|channel| channel.id) {
            cx.spawn(self.connect_to_voice_channel(channel_id)).detach();
        }
    }
}

impl ServerConnectionState {
    pub fn fetch_connected_clients(
        &self,
    ) -> impl AsyncFnOnce(WeakEntity<Self>, &mut AsyncApp) + 'static {
        let connection = self.rpc.clone();

        async move |this, cx| {
            let Ok(users) = GetConnectedUsers::execute(&connection, &()).await else {
                return;
            };

            this.update(cx, |this, cx| {
                for user in users {
                    this.connected_clients.insert(
                        user.id.value,
                        ConnectedClient {
                            name: SharedString::new(user.username),
                            lost_connection: user.lost_connection,
                        },
                    );
                }

                cx.notify();
            })
            .ok();
        }
    }

    #[cfg(target_os = "linux")]
    pub fn start_screencast(&self, framerate: f64, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            let Some((connection, streaming)) = this
                .read_with(cx, |this, _cx| (this.rpc.clone(), this.streaming.clone()))
                .ok()
            else {
                return;
            };

            if let Some(mut preview) = streaming.start_screencast(framerate).await {
                // Wait for the first frame to get width and height
                // TODO: Do it properly. Portal should report the size?
                let (width, height) = loop {
                    if let Some(frame) = preview.recv().await {
                        break (frame.width, frame.height);
                    };
                };

                let Ok(_params) = StartScreenCast::execute(
                    &connection,
                    &StartScreenCastRequest { width, height },
                )
                .await
                else {
                    streaming.stop_screencast().await;

                    cx.window_handle()
                        .update(cx, |_, window, cx| {
                            window.push_notification(
                                Notification::error(
                                    "Unable to start the screencast, the server returned an error",
                                ),
                                cx,
                            );
                        })
                        .ok();

                    return;
                };

                // TODO: Update stream params

                this.update(cx, move |this, cx| {
                    this.set_screencast_preview(preview, cx);
                })
                .ok();
            }
        })
        .detach();
    }

    #[cfg(target_os = "linux")]
    pub fn stop_screencast(
        &self,
    ) -> impl AsyncFnOnce(WeakEntity<Self>, &mut AsyncWindowContext) + 'static {
        let connection = self.rpc.clone();
        let streaming = self.streaming.clone();

        async move |this, cx| {
            let is_streaming = this
                .read_with(cx, |this, _cx| this.screencast_preview_task.is_some())
                .unwrap();

            if !is_streaming {
                return;
            }

            streaming.stop_screencast().await;

            this.update(cx, |this, _cx| {
                this.preview_frame = None;
                this.screencast_preview_task = None;
            })
            .ok();

            if StopScreenCast::execute(&connection, &Empty).await.is_err() {
                cx.window_handle()
                    .update(cx, |_, window, cx| {
                        window.push_notification(
                            Notification::error(
                                "Unable to stop the screencast, the server returned an error",
                            ),
                            cx,
                        );
                    })
                    .ok();
            };
        }
    }

    #[cfg(target_os = "linux")]
    pub fn set_screencast_preview(
        &mut self,
        mut preview: FrameRecv<gpui_kit::DMABuffer>,
        cx: &mut Context<Self>,
    ) {
        self.screencast_preview_task = Some(cx.spawn(async move |this, cx| {
            while let Some(frame) = preview.recv().await {
                this.update(cx, |this, cx| {
                    this.preview_frame = Some(frame);

                    cx.notify();
                })
                .ok();
            }
        }));
    }

    #[cfg(target_os = "linux")]
    pub fn join_screencast(
        &self,
        user_id: UserId,
    ) -> impl AsyncFnOnce(WeakEntity<Self>, &mut AsyncWindowContext) + 'static {
        let connection = self.rpc.clone();
        let streaming = self.streaming.clone();

        let stop_screncast = self.stop_screencast();
        let leave_screencast = self.leave_screencast();

        async move |this, cx| {
            stop_screncast(this.clone(), cx).await;
            leave_screencast(this.clone(), cx).await;

            match JoinScreenCast::execute(&connection, &JoinScreenCastRequest { user_id, mtu: 0 })
                .await
            {
                Ok(params) => {
                    let (frame_tx, mut frame_rx) = frame_channel();

                    let this = this.upgrade().unwrap();
                    this.update(cx, |this, cx| {
                        this.active_stream_id = Some(user_id);
                        this.watching_frame_task = Some(cx.spawn(async move |this, cx| {
                            while let Some(frame) = frame_rx.recv().await {
                                this.update(cx, |this, cx| {
                                    this.watching_frame = Some(frame);

                                    cx.notify();
                                })
                                .ok();
                            }
                        }));
                    });

                    streaming.register_video_stream(user_id, frame_tx, params);

                    _ = RequestIDRFrame::execute(&connection, &RequestIDRFramePayload { user_id })
                        .await;
                }
                Err(err) => {
                    println!("Error: {err:?}");

                    cx.window_handle()
                        .update(cx, |_, window, cx| {
                            window.push_notification(
                                Notification::error(
                                    "Unable to join the screencast, the server returned an error",
                                ),
                                cx,
                            );
                        })
                        .ok();
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    pub fn leave_screencast(
        &self,
    ) -> impl AsyncFnOnce(WeakEntity<Self>, &mut AsyncWindowContext) + 'static {
        let connection = self.rpc.clone();
        let streaming = self.streaming.clone();

        async move |this, cx| {
            let Ok((false, Some(user_id))) = this.read_with(cx, |this, _cx| {
                (this.watching_frame.is_none(), this.active_stream_id)
            }) else {
                return;
            };

            this.update(cx, |this, _cx| {
                this.watching_frame_task = None;
                this.watching_frame = None;
                this.active_stream_id = None;
            })
            .ok();

            streaming.unregister_video_stream(user_id);

            if LeaveScreenCast::execute(&connection, &LeaveScreenCastRequest { user_id })
                .await
                .is_err()
            {
                cx.window_handle()
                    .update(cx, |_, window, cx| {
                        window.push_notification(
                            Notification::error(
                                "Unable to leave the screencast, the server returned an error",
                            ),
                            cx,
                        );
                    })
                    .ok();
            };
        }
    }

    #[cfg(target_os = "linux")]
    pub fn is_streaming(&self) -> bool {
        self.screencast_preview_task.is_some()
    }

    #[cfg(target_os = "linux")]
    pub fn is_watching_stream(&self) -> bool {
        self.watching_frame_task.is_some()
    }
}

/// ==========================
/// Voice Chat Functions
/// ==========================
impl ServerConnectionState {
    pub fn noise_reduction(&self) -> NoiseReductionAlgorithm {
        self.noise_reduction
    }

    pub fn set_noise_reduction(
        &mut self,
        noise_reduction: NoiseReductionAlgorithm,
        cx: &mut Context<Self>,
    ) {
        self.noise_reduction = noise_reduction;
        cx.spawn({
            let streaming = self.streaming.clone();

            async move |_this, _cx| {
                streaming.set_noise_reduction(noise_reduction).await;
            }
        })
        .detach();

        cx.notify();
    }

    pub fn get_active_channel(&self) -> Option<&VoiceChannel> {
        self.active_voice_channel_id
            .and_then(|id| self.voice_channels.iter().find(|channel| channel.id == id))
    }

    pub fn get_active_channel_mut(&mut self) -> Option<&mut VoiceChannel> {
        self.active_voice_channel_id.and_then(|id| {
            self.voice_channels
                .iter_mut()
                .find(|channel| channel.id == id)
        })
    }

    pub fn get_voice_channel(&self, id: VoiceChannelId) -> Option<&VoiceChannel> {
        self.voice_channels.iter().find(|channel| channel.id == id)
    }

    pub fn get_voice_channel_mut(&mut self, id: VoiceChannelId) -> Option<&mut VoiceChannel> {
        self.voice_channels
            .iter_mut()
            .find(|channel| channel.id == id)
    }

    pub fn sync_server_state(&mut self, cx: &mut Context<Self>) {
        if self.get_active_channel().is_none() {
            return;
        }

        let connection = self.rpc.clone();

        cx.spawn(async move |this, cx| {
            let Some((is_sound_off, is_mic_off, is_streaming)) = this
                .read_with(cx, |this, _cx| {
                    (
                        !this.is_playback_enabled,
                        !this.is_capture_enabled,
                        cfg_select! {
                            target_os = "linux" => this.preview_frame.is_some(),
                            _ => false
                        },
                    )
                })
                .ok()
            else {
                return;
            };

            let _response = UpdateVoiceChannelUserState::execute(
                &connection,
                &VoiceChannelUserState {
                    is_sound_off,
                    is_mic_off,
                    is_streaming,
                },
            )
            .await;
        })
        .detach();
    }

    pub fn toggle_capture(&mut self, cx: &mut Context<Self>) {
        self.is_capture_enabled = !self.is_capture_enabled;

        if !self.is_playback_enabled && self.is_capture_enabled {
            self.is_playback_enabled = true;

            let playback = self.streaming.get_playback_controller();
            playback.set_enabled(true);
        }

        let capture = self.streaming.get_capture_controller();
        capture.set_enabled(self.is_capture_enabled);

        self.sync_server_state(cx);
    }

    pub fn toggle_playback(&mut self, cx: &mut Context<Self>) {
        self.is_playback_enabled = !self.is_playback_enabled;

        if !self.is_playback_enabled {
            self.is_capture_enabled = false;

            let capture = self.streaming.get_capture_controller();
            capture.set_enabled(false);
        }

        let playback = self.streaming.get_playback_controller();
        playback.set_enabled(self.is_playback_enabled);

        self.sync_server_state(cx);
    }

    fn connect_to_voice_channel(
        &mut self,
        id: VoiceChannelId,
    ) -> impl AsyncFn(WeakEntity<Self>, &mut AsyncApp) + 'static {
        let user_id = self.user_id;
        let connection = self.rpc.clone();
        let server_address = self.rpc_info.server_address.clone();

        let fetch_voice_channels = self.fetch_voice_channels();

        async move |this, cx| {
            let _response =
                JoinVoiceChannel::execute(&connection, &JoinVoiceChannelPayload { channel_id: id })
                    .await;

            fetch_voice_channels(this.clone(), cx).await;
            this.update(cx, |this, cx| {
                if this.get_voice_channel(id).is_none() {
                    return;
                }

                this.active_voice_channel_id = Some(id);
                if let Some(channel) = this.get_active_channel_mut() {
                    channel.modify(
                        user_id,
                        |member| {
                            member.lost_connection = false;
                            true
                        },
                        cx,
                    );

                    let channel_members =
                        channel.members.read(cx).keys().copied().collect::<Vec<_>>();

                    let streaming = this.streaming.clone();
                    cx.spawn(async move |_this, _cx| {
                        streaming.set_voice_members(channel_members).await;
                    })
                    .detach();
                }

                this.streaming
                    .connect(user_id, format!("{server_address}:9899").parse().unwrap());

                let capture = this.streaming.get_capture_controller();
                capture.set_enabled(this.is_capture_enabled);

                let playback = this.streaming.get_playback_controller();
                playback.set_enabled(this.is_playback_enabled);

                this.sync_server_state(cx);
                cx.notify();
            })
            .ok();
        }
    }

    pub fn join_voice_channel(&mut self, id: VoiceChannelId, cx: &mut Context<Self>) {
        if let Some(channel) = self.get_active_channel()
            && channel.id == id
        {
            return;
        }

        cx.spawn(self.connect_to_voice_channel(id)).detach();
    }

    pub fn leave_voice_channel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let user_id = self.user_id;
        if let Some(channel) = self.get_active_channel_mut() {
            channel.remove(user_id, cx);
        };

        self.active_voice_channel_id = None;
        self.streaming.disconnect();

        let rpc = self.rpc.clone();
        #[cfg(target_os = "linux")]
        let (stop_screencast, leave_screencast) = (self.stop_screencast(), self.leave_screencast());

        cx.spawn_in(window, async move |_this, _cx| {
            #[cfg(target_os = "linux")]
            {
                stop_screencast(_this.clone(), _cx).await;
                leave_screencast(_this, _cx).await;
            }

            let _ = LeaveVoiceChannel::execute(&rpc, &Empty).await;
        })
        .detach();
    }

    pub fn fetch_voice_channels(&self) -> impl AsyncFn(WeakEntity<Self>, &mut AsyncApp) + 'static {
        let connection = self.rpc.clone();

        async move |this, cx| {
            let response = GetVoiceChannels::execute(&connection, &Empty).await;

            let Ok(channels) = response else {
                // TODO: Send notification with an error
                return;
            };

            this.update(cx, move |this, cx| {
                for channel in channels {
                    if let Some(voice_channel) = this
                        .voice_channels
                        .iter_mut()
                        .find(|item| item.id == channel.id)
                    {
                        for member in channel.members.iter() {
                            voice_channel.insert_if_new(
                                VoiceChannelMember::new(
                                    member.id,
                                    member.name.clone().into(),
                                    member.state,
                                    member.lost_connection,
                                    cx,
                                ),
                                cx,
                            );
                        }

                        voice_channel.retain(
                            |member| channel.members.iter().any(|item| member.id == item.id),
                            cx,
                        );
                    } else {
                        let members = channel
                            .members
                            .iter()
                            .map(|member| {
                                (
                                    member.id.value,
                                    VoiceChannelMember::new(
                                        member.id,
                                        member.name.clone().into(),
                                        member.state,
                                        member.lost_connection,
                                        cx,
                                    ),
                                )
                            })
                            .collect::<BTreeMap<_, _>>();

                        this.voice_channels.push(VoiceChannel {
                            id: channel.id,
                            name: channel.name.into(),
                            members: cx.new(move |_| members),
                        });
                    }
                }
            })
            .ok();
        }
    }
}

/// ==========================
/// Event subscriptions
/// ==========================
impl ServerConnectionState {
    fn watch_voice_channel_updates(
        &self,
    ) -> impl AsyncFn(WeakEntity<Self>, &mut AsyncApp) + 'static {
        let connection = self.rpc.clone();
        let fetch_voice_channels = self.fetch_voice_channels();

        async move |this, cx| {
            let mut subscription = connection.subscribe::<VoiceChannelUpdate>();

            while let Some(event) = subscription.recv().await {
                let channel_id = event.channel_id;
                let channel = this
                    .read_with(cx, |this, _cx| this.get_voice_channel(channel_id).cloned())
                    .unwrap();

                let Some(channel) = channel else {
                    fetch_voice_channels(this.clone(), cx).await;

                    continue;
                };

                match event.message {
                    VoiceChannelUpdateMessage::UserConnected(user_id) => {
                        // If user is already present, skip processing
                        if channel.contains(user_id, cx) {
                            channel.modify(
                                user_id,
                                |member| {
                                    member.lost_connection = false;
                                    true
                                },
                                cx,
                            );

                            continue;
                        }

                        let user =
                            GetUserInfo::execute(&connection, &GetUserPayload { id: user_id })
                                .await;

                        let Ok(Some(user)) = user else {
                            continue;
                        };

                        this.update(cx, |this, cx| {
                            let streaming = this.streaming.clone();
                            let active_voice_channel_id = this.active_voice_channel_id;

                            let Some(channel) = this.get_voice_channel_mut(channel_id) else {
                                return;
                            };

                            let member = VoiceChannelMember::new(
                                user.id,
                                user.username.into(),
                                VoiceChannelUserState::default(),
                                user.lost_connection,
                                cx,
                            );

                            if active_voice_channel_id == Some(channel_id) {
                                cx.spawn({
                                    let streaming = streaming.clone();

                                    async move |_this, _cx| {
                                        streaming.add_voice_member(user_id).await;
                                    }
                                })
                                .detach();
                            }

                            channel.insert_if_new(member, cx);

                            cx.notify();
                        })
                        .ok();
                    }
                    VoiceChannelUpdateMessage::UserDisconnected(user_id) => {
                        this.update(cx, |this, cx| {
                            let streaming = this.streaming.clone();
                            let active_voice_channel_id = this.active_voice_channel_id;

                            let Some(channel) = this.get_voice_channel_mut(channel_id) else {
                                return;
                            };

                            channel.remove(user_id, cx);
                            if active_voice_channel_id == Some(channel_id) {
                                cx.spawn({
                                    let streaming = streaming.clone();

                                    async move |_this, _cx| {
                                        streaming.remove_voice_member(user_id).await;
                                    }
                                })
                                .detach();
                            }

                            cx.notify();
                        })
                        .ok();
                    }
                    VoiceChannelUpdateMessage::UserStateUpdated((user_id, state)) => {
                        this.update(cx, |this, cx| {
                            let Some(channel) = this.get_voice_channel_mut(channel_id) else {
                                return;
                            };

                            channel.modify(
                                user_id,
                                |member| {
                                    member.state = state;

                                    true
                                },
                                cx,
                            );
                        })
                        .ok();
                    }
                }
            }
        }
    }

    fn watch_device_registry_updates(
        &self,
    ) -> impl AsyncFn(WeakEntity<Self>, &mut AsyncApp) + 'static {
        async move |this, cx| {
            let mut subscription = this
                .read_with(cx, |this, _cx| this.streaming.get_device_registry())
                .unwrap()
                .subscribe();

            loop {
                let registry = subscription.recv().await;

                let input = registry.get_input_devices();
                let output = registry.get_output_devices();

                this.update(cx, move |this, cx| {
                    this.input_devices = input;
                    this.output_devices = output;

                    cx.notify();
                })
                .ok();
            }
        }
    }

    fn watch_playback_state_updates(
        &self,
    ) -> impl AsyncFn(WeakEntity<Self>, &mut AsyncApp) + 'static {
        let streaming = self.streaming.clone();

        async move |this, cx| {
            let mut subscription = streaming.subscribe_to_playback_updates();
            while let Ok(msg) = subscription.recv().await {
                this.update(cx, |this, cx| match msg {
                    PlaybackToUIMessage::IsTalking((user_id, is_talking)) => {
                        if let Some(channel) = this.get_active_channel_mut() {
                            channel.modify(
                                UserId::new(user_id),
                                |member| {
                                    member.is_talking = is_talking;
                                    true
                                },
                                cx,
                            );
                        }
                    }
                })
                .ok();
            }
        }
    }

    fn watch_streaming_state_updates(
        &self,
    ) -> impl AsyncFn(WeakEntity<Self>, &mut AsyncApp) + 'static {
        let self_id = self.user_id;
        let streaming = self.streaming.clone();

        async move |this, cx| {
            let mut subscription = streaming.subscribe_to_streaming_updates();
            while let Ok(msg) = subscription.recv().await {
                this.update(cx, |this, cx| match msg {
                    StreamingToUIMessage::IsTalking(is_talking) => {
                        if let Some(channel) = this.get_active_channel_mut() {
                            channel.modify(
                                self_id,
                                |member| {
                                    member.is_talking = is_talking;
                                    true
                                },
                                cx,
                            );
                        }
                    }
                    StreamingToUIMessage::Latency(value) => {
                        this.server_latency = value;
                        cx.notify();
                    }
                })
                .ok();
            }
        }
    }

    pub fn watch_connected_clients_updates(
        &self,
    ) -> impl AsyncFnOnce(WeakEntity<Self>, &mut AsyncApp) + 'static {
        let connection = self.rpc.clone();

        async move |this, cx| {
            let mut subscription = connection.subscribe::<UserConnectionUpdate>();

            while let Some(event) = subscription.recv().await {
                this.update(cx, move |this, cx| {
                    match event.message {
                        UserConnectionUpdateMessage::Connected(user) => {
                            this.connected_clients
                                .entry(user.id.value)
                                .and_modify(|user| user.lost_connection = false)
                                .or_insert(ConnectedClient {
                                    name: SharedString::new(user.username),
                                    lost_connection: user.lost_connection,
                                });
                        }
                        UserConnectionUpdateMessage::Disconnected => {
                            this.connected_clients.remove(&event.user_id.value);
                        }
                        UserConnectionUpdateMessage::LostConnection((
                            user_id,
                            voice_channel_id,
                        )) => {
                            if let Some(client) = this.connected_clients.get_mut(&user_id.value) {
                                client.lost_connection = true;
                            }

                            if let Some(channel) =
                                voice_channel_id.and_then(|id| this.get_voice_channel_mut(id))
                            {
                                channel.modify(
                                    user_id,
                                    |member| {
                                        member.lost_connection = true;
                                        true
                                    },
                                    cx,
                                );
                            }
                        }
                    }

                    cx.notify();
                })
                .ok();
            }
        }
    }
}
