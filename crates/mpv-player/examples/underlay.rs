//! cargo run -p mpv-player --example underlay -- <url> [user-agent]
//! Set MPV_PLAYER_EXIT_AFTER to a number of seconds for a bounded smoke test.
use mpv_player::{Event, Player};
use slint::{ComponentHandle, GraphicsAPI, RenderingState};
use std::{env, time::Duration};

slint::slint! {
    #[edition = "1.19"]
    export component Underlay inherits Window {
        title: "SimpleLive · mpv underlay";
        preferred-width: 960px;
        preferred-height: 540px;
        background: transparent;
        in property <string> status: "Opening stream…";
        Rectangle {
            y: parent.height - self.height;
            width: parent.width;
            height: 50px;
            background: #10151caa;
            Text {
                x: 20px;
                width: parent.width - 40px;
                height: parent.height;
                vertical-alignment: center;
                color: white;
                font-size: 17px;
                text: "SimpleLive    /    " + root.status;
            }
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args().skip(1);
    let url = args.next().ok_or("Usage: underlay <url> [user-agent]")?;
    let headers: Vec<_> = args
        .next()
        .map(|ua| ("User-Agent".into(), ua))
        .into_iter()
        .collect();
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name(env::var("MPV_RENDERER").unwrap_or("skia-opengl".into()))
        .require_opengl()
        .select()?;
    let ui = Underlay::new()?;
    if let Some((x, y)) = env::var("MPV_POS").ok().and_then(|v| { let (x, y) = v.split_once(',')?; Some((x.parse().ok()?, y.parse().ok()?)) }) {
        ui.window().set_position(slint::PhysicalPosition::new(x, y));
    }
    let weak = ui.as_weak();
    let mut player = None;
    ui.window().set_rendering_notifier(move |state, api| {
        let result = (|| -> anyhow::Result<()> {
            match state {
                RenderingState::RenderingSetup => {
                    let GraphicsAPI::NativeOpenGL { get_proc_address } = api else {
                        anyhow::bail!("The underlay requires native OpenGL");
                    };
                    let p = Player::new(get_proc_address)?;
                    let window = weak.clone();
                    p.set_redraw_callback(move || {
                        let _ = window.upgrade_in_event_loop(|ui| ui.window().request_redraw());
                    });
                    if env::var_os("MPV_MUTE").is_some() {
                        p.set_mute(true)?;
                    }
                    p.load(&url, &headers, 1)?;
                    player = Some(p);
                }
                RenderingState::BeforeRendering => {
                    if let (Some(p), Some(ui)) = (&player, weak.upgrade()) {
                        while let Some((_, event)) = p.try_recv() {
                            println!("{event:?}");
                            match event {
                                Event::Buffering(true) => ui.set_status("Buffering…".into()),
                                Event::PlaybackStarted | Event::Buffering(false) => {
                                    ui.set_status("Playing".into())
                                }
                                Event::Error(_) | Event::EndOfFile => {
                                    let _ = slint::quit_event_loop();
                                }
                                _ => {}
                            }
                        }
                        let size = ui.window().size();
                        p.render(0, size.width as i32, size.height as i32)?;
                    }
                }
                RenderingState::RenderingTeardown => drop(player.take()),
                _ => {}
            }
            Ok(())
        })();
        if let Err(err) = result {
            eprintln!("Underlay failed: {err:#}");
            let _ = slint::quit_event_loop();
        }
    })?;
    if let Ok(seconds) = env::var("MPV_PLAYER_EXIT_AFTER") {
        slint::Timer::single_shot(Duration::from_secs(seconds.parse()?), || {
            let _ = slint::quit_event_loop();
        });
    }
    ui.run()?;
    Ok(())
}
