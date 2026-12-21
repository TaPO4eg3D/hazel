// Disable command line from opening on release mode
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::rc::Rc;

use anyhow::Result;
use clap::Parser;

use gpui_kit::{
    App, AppContext as _, AsyncWindowContext, Context, Entity, IntoElement, ParentElement as _,
    Render, Styled as _, Subscription, Task, Window, WindowOptions, application,
    base::Root,
    component::{Theme, ThemeRegistry, WindowExt},
    div,
};

use rpc::{
    client::ClientConnection,
    models::{
        auth::{
            GetSessionKey, GetSessionKeyError, GetSessionKeyPayload, GetSessionKeyResponse, Login,
            LoginError, LoginPayload, SessionKey,
        },
        common::{APIError, RPCMethod},
        markers::UserId,
    },
};

use client::{
    assets::Assets,
    components::connection_state::RpcConnectionInfo,
    db::{self, DBConnectionManager, entity::registry},
    gpui_tokio::{self, Tokio},
    screens::{
        login::{ConnectionInfo, ConnectionInfoRaw, LoginScreen},
        workspace::WorkspaceScreen,
    },
};
use sea_orm::{ActiveModelTrait as _, ActiveValue::Set};

pub struct MainWindow {
    /// We're logging into a server within this task
    connection_task: Option<Task<Result<()>>>,
    connection_info: Entity<ConnectionInfo>,

    disconnect_subscription: Option<Subscription>,
    workspace_screen: Option<Entity<WorkspaceScreen>>,
}

impl MainWindow {
    fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.connection_task = Some(cx.spawn_in(window, async move |this, cx| {
            let info = this.read_with(cx, |this, cx| {
                this.connection_info.read_with(cx, |this, cx| {
                    let username = this
                        .username
                        .read_with(cx, |this, _cx| this.value().to_string());

                    let password = this
                        .password
                        .read_with(cx, |this, _cx| this.value().to_string());

                    let server_address = this
                        .server_address
                        .read_with(cx, |this, _cx| this.value().to_string());

                    let session_key = this.session_key.clone();

                    ConnectionInfoRaw {
                        username,
                        password,
                        server_address,
                        session_key,
                    }
                })
            })?;

            let connection = Tokio::spawn(cx, {
                let server_address = info.server_address.clone();

                async move { ClientConnection::new(&format!("{server_address}:9898")) }
            })
            .await?;

            // We already have a key stored in the DB
            if let Some(session_key) = info.session_key {
                match rmp_serde::from_slice::<SessionKey>(&session_key) {
                    Ok(session_key) => {
                        let result = Login::execute(
                            &connection,
                            &LoginPayload {
                                session_key: session_key.clone(),
                            },
                        )
                        .await;

                        if result.is_ok() {
                            this.update_in(cx, |this, window, cx| {
                                let workspace_screen = cx.new(|cx| {
                                    WorkspaceScreen::new(
                                        UserId::new(session_key.body.user_id),
                                        connection,
                                        RpcConnectionInfo {
                                            session_key,
                                            server_address: info.server_address.clone(),
                                        },
                                        window,
                                        cx,
                                    )
                                });

                                this.disconnect_subscription = Some(cx.subscribe(
                                    &workspace_screen,
                                    |this, _view, _ev, cx| {
                                        this.disconnect_subscription = None;
                                        this.workspace_screen = None;

                                        cx.notify();
                                    },
                                ));
                                this.workspace_screen = Some(workspace_screen);

                                cx.notify();
                            })?;
                        } else {
                            this.update(cx, |this, cx| {
                                this.connection_info.update(cx, |this, _cx| {
                                    this.session_key = None;
                                })
                            })?;

                            cx.window_handle()
                                .update(cx, |_, window, cx| {
                                    window.push_notification(
                                        "Stale session, please log in again",
                                        cx,
                                    );
                                })
                                .ok();
                        }
                    }
                    Err(_) => {
                        this.update(cx, |this, cx| {
                            this.connection_info.update(cx, |this, _cx| {
                                this.session_key = None;
                            })
                        })?;

                        cx.window_handle()
                            .update(cx, |_, window, cx| {
                                window.push_notification("Stale session, please log in again", cx);
                            })
                            .ok();
                    }
                };
            } else {
                // No data in the DB, trying to log in using provided credentials
                let response = GetSessionKey::execute(
                    &connection,
                    &GetSessionKeyPayload {
                        login: info.username,
                        password: info.password,
                    },
                )
                .await;

                let notify = |msg: &'static str, cx: &mut AsyncWindowContext| {
                    cx.update(|window, cx| {
                        window.push_notification(msg, cx);
                    })
                    .ok();
                };

                match response {
                    Ok(value) => {
                        let session_key = match value {
                            GetSessionKeyResponse::NewUser(key) => {
                                notify("Successfully registered!", cx);
                                key
                            }
                            GetSessionKeyResponse::ExistingUser(key) => {
                                notify("Successfully logged in!", cx);
                                key
                            }
                        };

                        let db = DBConnectionManager::get(cx);
                        let session_key_bytes = rmp_serde::to_vec(&session_key).unwrap();

                        Tokio::spawn(cx, {
                            let server_address = info.server_address.clone();

                            async move {
                                let registry = DBConnectionManager::get_registry(&db).await;
                                let mut registry: registry::ActiveModel = registry.into();

                                registry.session_key = Set(Some(session_key_bytes));
                                registry.last_connected_server = Set(Some(server_address));

                                registry.update(&db).await.unwrap();
                            }
                        })
                        .await?;

                        let data: Result<(), LoginError> = connection
                            .execute(
                                "Login",
                                &LoginPayload {
                                    session_key: session_key.clone(),
                                },
                            )
                            .await
                            .expect("invalid params");

                        data.expect("We just logged in, it should not fail");

                        this.update_in(cx, |this, window, cx| {
                            let workspace_screen = cx.new(|cx| {
                                WorkspaceScreen::new(
                                    UserId::new(session_key.body.user_id),
                                    connection,
                                    RpcConnectionInfo {
                                        session_key,
                                        server_address: info.server_address.clone(),
                                    },
                                    window,
                                    cx,
                                )
                            });

                            this.disconnect_subscription =
                                Some(cx.subscribe(&workspace_screen, |this, _view, _ev, cx| {
                                    this.disconnect_subscription = None;
                                    this.workspace_screen = None;

                                    cx.notify();
                                }));
                            this.workspace_screen = Some(workspace_screen);

                            cx.notify();
                        })?;
                    }
                    Err(err) => match err {
                        APIError::Err(GetSessionKeyError::UserAlreadyExists) => {
                            notify("incorrect password!", cx);
                        }
                        _ => {
                            cx.update(|window, cx| {
                                window.push_notification(format!("{err:?}"), cx);
                            })
                            .ok();
                        }
                    },
                }
            }

            Ok::<_, anyhow::Error>(())
        }));
    }
}

impl Render for MainWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut root = div().size_full();

        if let Some(workspace_screen) = self.workspace_screen.as_ref() {
            root = root.child(workspace_screen.clone())
        } else {
            root = root.child(
                LoginScreen::new(self.connection_info.clone())
                    .on_click(cx.listener(|this, _, window, cx| {
                        if this.connection_task.is_none() {
                            this.connect(window, cx);
                        } else {
                            this.connection_task = None;
                        }
                    }))
                    .is_connecting(
                        self.connection_task
                            .as_ref()
                            .is_some_and(|task| !task.is_ready()),
                    ),
            )
        }

        root
    }
}

pub fn init_theme(cx: &mut App) {
    Assets::load_fonts(cx).expect("Font load should not fail");

    let config = ThemeRegistry::global(cx)
        .themes()
        .get("Default Dark")
        .unwrap()
        .clone();

    let mut config = (*config).clone();
    config.font_family = Some("Geist".into());

    let config = Rc::new(config);
    Theme::global_mut(cx).apply_config(&config);
}

#[derive(Parser, Debug)]
#[command(version, about, long_about = None)]
struct Args {
    #[arg(short, long)]
    profile: Option<String>,

    #[arg(long, default_value = "false")]
    audio_debug: bool,
}

fn main() {
    let args = Args::parse();
    let app = application().with_assets(Assets);

    app.run(move |cx| {
        gpui_kit::init(cx);
        gpui_tokio::init(cx);

        init_theme(cx);

        cx.spawn(async move |cx| {
            let profile = args.profile.unwrap_or("default".into());
            db::init(cx, profile).await.unwrap();

            cx.open_window(WindowOptions::default(), |window, cx| {
                // Catch window close event and trigger app quit
                // manually to allow deeply nested hooks on app quit properly be invoked
                window.on_window_should_close(cx, |_window, cx| {
                    cx.quit();

                    false
                });

                let main_view = cx.new(|cx| MainWindow {
                    connection_task: None,
                    connection_info: cx.new(|cx| ConnectionInfo::new(window, cx)),

                    disconnect_subscription: None,
                    workspace_screen: None,
                });

                cx.spawn({
                    let main_view = main_view.downgrade();

                    async move |cx| {
                        // Check if we're already authorized
                        let db = DBConnectionManager::get(cx);

                        let registry = Tokio::spawn(cx, async move {
                            DBConnectionManager::get_registry(&db).await
                        })
                        .await?;

                        if let (Some(session_key), Some(server_address)) =
                            (registry.session_key, registry.last_connected_server)
                        {
                            main_view.update_in(cx, |this, window, cx| {
                                this.connection_info.update(cx, |this, cx| {
                                    this.session_key = Some(session_key);
                                    this.server_address.update(cx, |this, cx| {
                                        this.set_value(server_address, window, cx);
                                    })
                                });

                                this.connect(window, cx);
                            })?;
                        }

                        Ok::<_, anyhow::Error>(())
                    }
                })
                .detach();

                // For notifications and stuff, this should be the first
                // element of the window (aka root)
                cx.new(|cx| Root::new(main_view, window, cx))
            })
            .detach();

            Ok::<_, anyhow::Error>(())
        })
        .detach();
    });
}
