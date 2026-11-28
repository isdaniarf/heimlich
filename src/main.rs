use gpui_kit::component::{Theme, TitleBar};
use gpui_kit::{AppContext as _, Bounds, Focusable as _, WindowBounds, WindowOptions, px, size};

use heimlich::actions;
use heimlich::store::Store;
use heimlich::ui::workspace::Workspace;

fn main() {
    let store = match Store::open_default() {
        Ok(store) => store,
        Err(error) => {
            eprintln!("Heimlich cannot open its data folder: {error:#}");
            std::process::exit(1);
        }
    };

    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            actions::init(cx);
            Theme::sync_system_appearance(None, cx);

            let bounds = Bounds::centered(None, size(px(1280.), px(800.)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(760.), px(440.))),
                ..TitleBar::window_options()
            };
            let (window, workspace) = gpui_kit::open_window(options, cx, |window, cx| {
                let workspace = cx.new(|cx| Workspace::new(store, window, cx));
                workspace.focus_handle(cx).focus(window, cx);
                workspace.update(cx, |workspace, cx| workspace.sync_theme(window, cx));
                window
                    .observe_window_appearance({
                        let workspace = workspace.clone();
                        move |window, cx| {
                            workspace.update(cx, |workspace, cx| workspace.sync_theme(window, cx));
                        }
                    })
                    .detach();
                workspace
            })
            .expect("the main window must open");

            Workspace::register_actions(window, &workspace, cx);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            cx.activate(true);
        });
}
