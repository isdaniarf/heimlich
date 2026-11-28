use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::component::{Theme, ThemeMode, TitleBar};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Bounds, Entity, Modifiers, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, PlatformInput, Point, ScrollDelta, ScrollEvent,
    VisualTestAppContext, WindowBounds, WindowOptions, point, px, size,
};

use heimlich::actions;
use heimlich::store::Store;
use heimlich::ui::workspace::Workspace;
use tokio::task::JoinHandle;

#[path = "../tests/support/fake_postgres.rs"]
mod fake_postgres;

const POLL_INTERVAL: Duration = Duration::from_millis(15);
const DRAG_STEPS: usize = 4;

struct Driver {
    cx: VisualTestAppContext,
    window: AnyWindowHandle,
    workspace: Entity<Workspace>,
    output: PathBuf,
    fake_postgres: Option<JoinHandle<()>>,
}

impl Driver {
    fn settle(&mut self) {
        self.cx.run_until_parked();
        let _ = self.cx.update_window(self.window, |_, window, cx| {
            window.render_frame(cx);
        });
        self.cx.run_until_parked();
    }

    fn wait(&mut self, duration: Duration) {
        let started = Instant::now();
        while started.elapsed() < duration {
            self.cx.run_until_parked();
            std::thread::sleep(POLL_INTERVAL);
        }
        self.settle();
    }

    fn event(&mut self, event: PlatformInput) {
        let _ = self.cx.update_window(self.window, |_, window, cx| {
            window.dispatch_event(event, cx);
        });
        self.settle();
    }

    fn move_to(&mut self, position: Point<Pixels>) {
        self.event(PlatformInput::MouseMove(MouseMoveEvent {
            position,
            modifiers: Modifiers::default(),
            pressed_button: None,
        }));
    }

    fn click(&mut self, position: Point<Pixels>, button: MouseButton, click_count: usize) {
        self.click_with(position, button, click_count, Modifiers::default());
    }

    fn click_with(
        &mut self,
        position: Point<Pixels>,
        button: MouseButton,
        click_count: usize,
        modifiers: Modifiers,
    ) {
        self.move_to(position);
        for count in 1..=click_count {
            self.event(PlatformInput::MouseDown(MouseDownEvent {
                button,
                position,
                modifiers,
                click_count: count,
                first_mouse: false,
            }));
            self.event(PlatformInput::MouseUp(MouseUpEvent {
                button,
                position,
                modifiers,
                click_count: count,
            }));
        }
    }

    fn drag(&mut self, from: Point<Pixels>, to: Point<Pixels>) {
        let modifiers = Modifiers::default();
        self.move_to(from);
        self.event(PlatformInput::MouseDown(MouseDownEvent {
            button: MouseButton::Left,
            position: from,
            modifiers,
            click_count: 1,
            first_mouse: false,
        }));
        for step in 1..=DRAG_STEPS {
            let part = step as f32 / DRAG_STEPS as f32;
            self.event(PlatformInput::MouseMove(MouseMoveEvent {
                position: point(
                    from.x + (to.x - from.x) * part,
                    from.y + (to.y - from.y) * part,
                ),
                modifiers,
                pressed_button: Some(MouseButton::Left),
            }));
        }
        self.event(PlatformInput::MouseUp(MouseUpEvent {
            button: MouseButton::Left,
            position: to,
            modifiers,
            click_count: 1,
        }));
    }

    fn clipboard_text(&mut self) -> Option<String> {
        self.cx.update(|cx| cx.read_from_clipboard().and_then(|item| item.text()))
    }

    fn scroll(&mut self, position: Point<Pixels>, delta_y: f32) {
        self.event(PlatformInput::Scroll(ScrollEvent {
            position,
            delta: ScrollDelta::Pixels(point(px(0.), px(delta_y))),
            ..Default::default()
        }));
    }

    fn shot(&mut self, name: &str) {
        self.settle();
        let path = self.output.join(format!("{name}.png"));
        match self.cx.capture_screenshot(self.window) {
            Ok(image) => match image.save(&path) {
                Ok(()) => println!("shot {}", path.display()),
                Err(error) => println!("shot failed: {error}"),
            },
            Err(error) => println!("shot failed: {error:#}"),
        }
    }

    fn run_line(&mut self, line: &str) {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            return;
        }
        let (command, rest) = line.split_once(' ').unwrap_or((line, ""));
        let numbers: Vec<f32> = rest
            .split_whitespace()
            .filter_map(|part| part.parse().ok())
            .collect();
        let position = || point(px(numbers[0]), px(numbers[1]));
        match command {
            "shot" => self.shot(rest),
            "move" => self.move_to(position()),
            "click" => self.click(position(), MouseButton::Left, 1),
            "dclick" => self.click(position(), MouseButton::Left, 2),
            "tclick" => self.click(position(), MouseButton::Left, 3),
            "rclick" => self.click(position(), MouseButton::Right, 1),
            "cmdclick" => self.click_with(position(), MouseButton::Left, 1, Modifiers::command()),
            "shiftclick" => self.click_with(position(), MouseButton::Left, 1, Modifiers::shift()),
            "altclick" => self.click_with(position(), MouseButton::Left, 1, Modifiers::alt()),
            "drag" => self.drag(position(), point(px(numbers[2]), px(numbers[3]))),
            "clip" => match self.clipboard_text() {
                Some(text) => println!("clip:\n{text}"),
                None => println!("clip: no text"),
            },
            "scroll" => self.scroll(position(), numbers[2]),
            "key" => {
                for keys in rest.split_whitespace() {
                    let _ = self.cx.update_window(self.window, |_, window, cx| {
                        window.press(keys, cx);
                    });
                    self.settle();
                }
            }
            "type" => {
                let _ = self.cx.update_window(self.window, |_, window, cx| {
                    window.input(rest, cx);
                });
                self.settle();
            }
            "wait" => self.wait(Duration::from_millis(numbers[0] as u64)),
            "advance" => {
                self.cx.advance_clock(Duration::from_millis(numbers[0] as u64));
                self.settle();
            }
            "fakepg" => {
                if let Some(server) = self.fake_postgres.take() {
                    server.abort();
                }
                if let Some(port) = numbers.first() {
                    let runtime = heimlich::db::runtime();
                    let address = ("127.0.0.1", *port as u16);
                    match runtime.block_on(tokio::net::TcpListener::bind(address)) {
                        Ok(listener) => {
                            self.fake_postgres = Some(runtime.spawn(fake_postgres::serve(listener)));
                        }
                        Err(error) => println!("fakepg failed: {error}"),
                    }
                }
            }
            "import" => {
                let workspace = self.workspace.clone();
                let path = PathBuf::from(rest);
                let _ = self.cx.update_window(self.window, |_, window, cx| {
                    workspace.update(cx, |workspace, cx| workspace.import_file(path, window, cx));
                });
                self.wait(Duration::from_millis(300));
            }
            "export" | "export-passwords" => {
                let workspace = self.workspace.clone();
                let path = PathBuf::from(rest);
                let include_passwords = command == "export-passwords";
                let _ = self.cx.update_window(self.window, |_, window, cx| {
                    workspace.update(cx, |workspace, cx| {
                        workspace.export_file(&path, include_passwords, window, cx)
                    });
                });
                self.settle();
            }
            "sh" => {
                let status = std::process::Command::new("sh").arg("-c").arg(rest).status();
                println!("sh exit: {status:?}");
            }
            "theme" => {
                let mode = if rest == "dark" {
                    ThemeMode::Dark
                } else {
                    ThemeMode::Light
                };
                self.cx.update(|cx| Theme::change(mode, None, cx));
                self.settle();
            }
            other => println!("unknown command: {other}"),
        }
    }
}

fn main() {
    let mut arguments = std::env::args().skip(1);
    let script = arguments.next().expect("usage: drive <script> <output-dir>");
    let output = PathBuf::from(arguments.next().expect("usage: drive <script> <output-dir>"));
    std::fs::create_dir_all(&output).expect("the output folder must exist");
    let script = std::fs::read_to_string(Path::new(&script)).expect("the script must be readable");
    let store = Store::open_default().expect("the data folder must open");

    let mut cx = VisualTestAppContext::with_asset_source(
        gpui_kit::platform::current_platform(false),
        Arc::new(gpui_kit::assets::AllAssets),
    );
    let (window, workspace) = cx.update(|cx| {
        gpui_kit::init(cx);
        actions::init(cx);
        Theme::change(ThemeMode::Light, None, cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: point(px(-10000.), px(-10000.)),
                size: size(px(1280.), px(800.)),
            })),
            focus: false,
            show: true,
            ..TitleBar::window_options()
        };
        let (window, workspace) = gpui_kit::open_window(options, cx, |window, cx| {
            cx.new(|cx| Workspace::new(store, window, cx))
        })
        .expect("the window must open");
        Workspace::register_actions(window, &workspace, cx);
        (window, workspace)
    });

    let mut driver = Driver {
        cx,
        window,
        workspace,
        output,
        fake_postgres: None,
    };
    driver.settle();
    let saved_clipboard = driver.cx.update(|cx| cx.read_from_clipboard());
    for line in script.lines() {
        println!("> {line}");
        driver.run_line(line);
    }
    if let Some(item) = saved_clipboard {
        driver.cx.update(|cx| cx.write_to_clipboard(item));
    }
}
