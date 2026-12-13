use std::rc::Rc;

#[cfg(target_os = "linux")]
use gpui_kit::surface;
use gpui_kit::{
    App, AppContext, ClickEvent, Entity, IntoElement, ParentElement, RenderOnce, SharedString,
    Styled, Window,
    base::{Disableable as _, IndexPath, StyledExt as _},
    component::{
        ActiveTheme as _, Icon, Sizable as _, Size,
        button::{Button, ButtonVariants as _},
        label::Label,
        select::{Select, SelectItem, SelectState},
    },
    div,
    prelude::FluentBuilder,
};

use crate::{assets::IconName, components::connection_state::ServerConnectionState};

#[derive(Clone, Copy, PartialEq, Eq)]
enum StreamingQuality {
    LowLatency,
    HighQuality,
}

impl SelectItem for StreamingQuality {
    type Value = Self;

    fn title(&self) -> SharedString {
        match self {
            Self::HighQuality => "High quality: 30FPS".into(),
            Self::LowLatency => "Low latency: 60FPS".into(),
        }
    }

    fn value(&self) -> &Self::Value {
        self
    }
}

impl From<StreamingQuality> for f64 {
    fn from(value: StreamingQuality) -> Self {
        match value {
            StreamingQuality::LowLatency => 60.,
            StreamingQuality::HighQuality => 30.,
        }
    }
}

struct CallRoomState {
    show_configuration: bool,
    select_state: Entity<SelectState<Vec<StreamingQuality>>>,
}

#[derive(IntoElement)]
pub struct CallRoom {
    streaming: Entity<ServerConnectionState>,
}

impl CallRoom {
    pub fn new(streaming: &Entity<ServerConnectionState>) -> Self {
        Self {
            streaming: streaming.clone(),
        }
    }
}

impl RenderOnce for CallRoom {
    fn render(
        self,
        window: &mut gpui_kit::Window,
        cx: &mut gpui_kit::App,
    ) -> impl gpui_kit::IntoElement {
        let room_state = window.use_state(cx, |window, cx| CallRoomState {
            show_configuration: false,
            select_state: cx.new(|cx| {
                SelectState::new(
                    vec![StreamingQuality::LowLatency, StreamingQuality::HighQuality],
                    Some(IndexPath::default()), // Select first item
                    window,
                    cx,
                )
            }),
        });

        let CallRoomState {
            show_configuration,
            select_state,
        } = room_state.read(cx);

        div()
            .p_3()
            .v_flex()
            .gap_4()
            .size_full()
            .child(
                ScreenSpace::new(&self.streaming, select_state.clone())
                    .show_configuration(*show_configuration)
                    .on_config({
                        let room_state = room_state.clone();

                        window.listener_for(
                            &self.streaming,
                            move |connection_state,
                                  quality: &Option<StreamingQuality>,
                                  window,
                                  cx| {
                                room_state.update(cx, |this, _cx| {
                                    this.show_configuration = false;
                                });

                                if let Some(quality) = *quality {
                                    #[cfg(target_os = "linux")]
                                    connection_state.start_screencast(quality.into(), window, cx);
                                }
                            },
                        )
                    }),
            )
            .child(
                ControlPanel::new(&self.streaming)
                    .disabled(*show_configuration)
                    .on_click({
                        move |_, _, cx| {
                            room_state.update(cx, |this, _cx| {
                                this.show_configuration = true;
                            });
                        }
                    }),
            )
    }
}

type OnConfigCallback = Rc<dyn Fn(&Option<StreamingQuality>, &mut Window, &mut App)>;

#[derive(IntoElement)]
struct ScreenSpace {
    streaming: Entity<ServerConnectionState>,
    show_configuration: bool,
    select_state: Entity<SelectState<Vec<StreamingQuality>>>,
    on_config: Option<OnConfigCallback>,
}

impl ScreenSpace {
    pub fn new(
        streaming: &Entity<ServerConnectionState>,
        select_state: Entity<SelectState<Vec<StreamingQuality>>>,
    ) -> Self {
        Self {
            show_configuration: false,
            select_state,
            streaming: streaming.clone(),
            on_config: None,
        }
    }

    fn show_configuration(mut self, value: bool) -> Self {
        self.show_configuration = value;
        self
    }

    fn on_config(
        mut self,
        value: impl Fn(&Option<StreamingQuality>, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_config = Some(Rc::new(value));
        self
    }
}

impl RenderOnce for ScreenSpace {
    fn render(
        self,
        _window: &mut gpui_kit::Window,
        cx: &mut gpui_kit::App,
    ) -> impl gpui_kit::IntoElement {
        let state = self.streaming.read(cx);

        div()
            .v_flex()
            .rounded_xl()
            .border_1()
            .size_full()
            .border_color(cx.theme().secondary)
            .when_else(
                self.show_configuration,
                |this| {
                    this.child(
                        div()
                            .v_flex()
                            .size_full()
                            .items_center()
                            .justify_center()
                            .child(
                                div()
                                    .v_flex()
                                    .max_size_80()
                                    .w_full()
                                    .p_4()
                                    .gap_4()
                                    .child(Select::new(&self.select_state).w_full())
                                    .child(
                                        div()
                                            .flex()
                                            .gap_2()
                                            .child(
                                                Button::new("screencast-decline-config")
                                                    .label("Cancel")
                                                    .danger()
                                                    .flex_1()
                                                    .when_some(
                                                        self.on_config.clone(),
                                                        |this, on_config| {
                                                            this.on_click(move |_, window, cx| {
                                                                on_config(&None, window, cx);
                                                            })
                                                        },
                                                    ),
                                            )
                                            .child(
                                                Button::new("screencast-accept-config")
                                                    .label("Confirm")
                                                    .flex_1()
                                                    .when_some(
                                                        self.on_config,
                                                        |this, on_config| {
                                                            this.on_click(move |_, window, cx| {
                                                                let select =
                                                                    self.select_state.read(cx);

                                                                on_config(
                                                                    &select
                                                                        .selected_value()
                                                                        .cloned(),
                                                                    window,
                                                                    cx,
                                                                );
                                                            })
                                                        },
                                                    ),
                                            ),
                                    ),
                            ),
                    )
                },
                |this| {
                    // When we do not display configuration
                    #[cfg(target_os = "linux")]
                    let this = {
                        this.when_some(state.preview_frame.as_ref(), |this, frame| {
                            this.child(surface(frame.clone()).size_full())
                        })
                        .when_some(state.watching_frame.as_ref(), |this, frame| {
                            this.child(surface(frame.clone()).size_full())
                        })
                        .when(
                            state.is_watching_stream() && state.watching_frame.is_none(),
                            |this| {
                                use gpui_kit::{
                                    component::{Sizable as _, label::Label, spinner::Spinner},
                                    px,
                                };

                                this.child(
                                    div()
                                        .v_flex()
                                        .size_full()
                                        .items_center()
                                        .justify_center()
                                        .child(
                                            div()
                                                .flex()
                                                .justify_center()
                                                .items_center()
                                                .child(Spinner::new().with_size(px(64.))),
                                        )
                                        .child(
                                            Label::new("Loading your stream...")
                                                .mt_4()
                                                .text_base()
                                                .font_semibold(),
                                        ),
                                )
                            },
                        )
                    };

                    let is_stream_playing = cfg_select! {
                        target_os = "linux" => state.is_streaming() || state.is_watching_stream(),
                        _ => false,
                    };

                    this.when(!is_stream_playing, |this| {
                        this.child(
                            div()
                                .v_flex()
                                .size_full()
                                .items_center()
                                .justify_center()
                                .child(
                                    div()
                                        .flex()
                                        .justify_center()
                                        .items_center()
                                        .size_16()
                                        .rounded_full()
                                        .border_1()
                                        .border_color(cx.theme().muted_foreground)
                                        .child(
                                            Icon::new(IconName::ScreenShare)
                                                .with_size(Size::Large)
                                                .text_color(cx.theme().muted_foreground),
                                        )
                                        .bg(cx.theme().secondary),
                                )
                                .child(
                                    Label::new("Stream is not selected")
                                        .mt_4()
                                        .text_base()
                                        .font_semibold(),
                                )
                                .child(
                                    Label::new(
                                        "Only one stream can be selected at a time. \
                                    Right click on a member and select \"Watch stream\" option",
                                    )
                                    .mt_2()
                                    .max_w_112()
                                    .text_center()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground),
                                ),
                        )
                    })
                },
            )
    }
}

type OnClickCallback = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

#[derive(IntoElement)]
struct ControlPanel {
    streaming: Entity<ServerConnectionState>,
    disabled: bool,
    on_click: Option<OnClickCallback>,
}

impl ControlPanel {
    pub fn new(streaming: &Entity<ServerConnectionState>) -> Self {
        Self {
            streaming: streaming.clone(),
            disabled: false,
            on_click: None,
        }
    }

    fn disabled(mut self, value: bool) -> Self {
        self.disabled = value;
        self
    }

    fn on_click(mut self, value: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Box::new(value));
        self
    }
}

impl RenderOnce for ControlPanel {
    fn render(self, window: &mut gpui_kit::Window, cx: &mut gpui_kit::App) -> impl IntoElement {
        let (can_stream, is_streaming, is_watching) = self.streaming.read_with(cx, |state, _| {
            (
                state.get_active_channel().is_some(),
                cfg_select! {
                    target_os = "linux" => state.is_streaming(),
                    _ => false,
                },
                cfg_select! {
                    target_os = "linux" => state.is_watching_stream(),
                    _ => false,
                },
            )
        });

        div()
            .p_4()
            .flex()
            .items_center()
            .rounded_xl()
            .border_1()
            .w_full()
            .border_color(cx.theme().secondary)
            .when(is_streaming, |this| {
                this.child(
                    Button::new("stop-streaming")
                        .icon(IconName::ScreenShare)
                        .label("Stop streaming")
                        .max_w_64()
                        .w_full()
                        .danger()
                        .on_click(window.listener_for(&self.streaming, |this, _, window, cx| {
                            #[cfg(target_os = "linux")]
                            cx.spawn_in(window, this.stop_screencast()).detach();
                        })),
                )
            })
            .when(is_watching, |this| {
                this.child(
                    Button::new("stop-watching")
                        .icon(IconName::ScreenShare)
                        .label("Stop watching")
                        .max_w_64()
                        .w_full()
                        .danger()
                        .on_click(window.listener_for(&self.streaming, |this, _, window, cx| {
                            #[cfg(target_os = "linux")]
                            cx.spawn_in(window, this.leave_screencast()).detach();
                        })),
                )
            })
            .when(!is_streaming && !is_watching, |this| {
                this.child(
                    Button::new("start-streaming")
                        .icon(IconName::ScreenShare)
                        .label("Share screen")
                        .max_w_64()
                        .w_full()
                        .disabled(self.disabled)
                        .when(!can_stream, |this| {
                            this.disabled(!can_stream)
                                .tooltip("Join a voice channel first")
                        })
                        .when(can_stream, |this| {
                            this.when_some(self.on_click, |this, on_click| this.on_click(on_click))
                        })
                        .primary(),
                )
            })
            .child(
                Label::new(if is_streaming {
                    "Your screen preview is playing"
                } else {
                    "No stream is playing"
                })
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .ml_auto(),
            )
    }
}
