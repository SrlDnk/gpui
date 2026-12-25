//! The on-screen keyboard that Windows has for touchscreens.

use super::WindowsWindowInner;
use crate::util::logical_point;
use futures::{StreamExt as _, channel::mpsc};
use gpui::{Bounds, Pixels, Point, Task, TextInputStateChange, WindowInsets, px};
use gpui_util::ResultExt as _;
use std::{cell::Cell, rc::Rc};
use windows::{
    UI::ViewManagement::InputPane,
    Win32::{
        Foundation::{HWND, POINT, RECT},
        Graphics::Gdi::ScreenToClient,
        System::{
            Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
            WinRT::IInputPaneInterop,
        },
        UI::Shell::{
            FrameworkInputPane, IFrameworkInputPane, IFrameworkInputPaneHandler,
            IFrameworkInputPaneHandler_Impl,
        },
    },
    core::{BOOL, Result, factory, implement},
};

/// The keyboard of Windows 11 stays 24 pixels above the bottom of the screen. No content fits
/// into a gap up to this size.
const LARGEST_GAP: Pixels = px(48.);

#[derive(Default)]
pub(super) struct TouchKeyboard {
    /// A tap whose text field may get the focus only in the next frame.
    tap: Cell<Option<Point<Pixels>>>,
    /// This window asked for the keyboard, so it also sends it away.
    asked: Cell<bool>,
    /// Where the keyboard is on the screen, while it is there.
    area: Cell<Option<RECT>>,
    listens: Cell<bool>,
    listener: Cell<Option<KeyboardListener>>,
    /// Tests that set this keep the requests here, so no keyboard comes up.
    #[cfg(test)]
    pub(super) requests: std::cell::RefCell<Option<Vec<bool>>>,
}

struct KeyboardListener {
    pane: IFrameworkInputPane,
    cookie: u32,
    _changes: Task<()>,
}

impl Drop for KeyboardListener {
    fn drop(&mut self) {
        // SAFETY: The cookie comes from this pane and is used once.
        unsafe { self.pane.Unadvise(self.cookie) }.log_err();
    }
}

#[implement(IFrameworkInputPaneHandler)]
struct KeyboardChanges(mpsc::UnboundedSender<Option<RECT>>);

impl IFrameworkInputPaneHandler_Impl for KeyboardChanges_Impl {
    fn Showing(&self, area: *const RECT, _: BOOL) -> Result<()> {
        // SAFETY: Windows passes null or a rectangle that outlives the call.
        self.0
            .unbounded_send(unsafe { area.as_ref() }.copied())
            .ok();
        Ok(())
    }

    fn Hiding(&self, _: BOOL) -> Result<()> {
        self.0.unbounded_send(None).ok();
        Ok(())
    }
}

impl WindowsWindowInner {
    /// Asks Windows to open or close the keyboard. Windows doesn't open it while a real keyboard
    /// is attached, unless the user chose so in the settings.
    pub(super) fn request_touch_keyboard(self: &Rc<Self>, open: bool) {
        self.state.touch_keyboard.asked.set(open);
        #[cfg(test)]
        if let Some(requests) = self.state.touch_keyboard.requests.borrow_mut().as_mut() {
            requests.push(open);
            return;
        }
        // The app can ask in the middle of an update, and a call to the keyboard handles messages
        // of this window while it waits.
        self.touch_keyboard_later(move |window| {
            window.listen_to_touch_keyboard();
            let Some(pane) = input_pane(window.hwnd).log_err() else {
                return;
            };
            let answer = if open { pane.TryShow() } else { pane.TryHide() };
            answer.log_err();
        });
    }

    pub(super) fn touch_keyboard_later(self: &Rc<Self>, act: impl FnOnce(&Rc<Self>) + 'static) {
        let window = Rc::downgrade(self);
        self.resources
            .executor
            .spawn(async move {
                if let Some(window) = window.upgrade()
                    && window.is_registered()
                {
                    act(&window);
                }
            })
            .detach();
    }

    /// A tap on the focused text field opens the keyboard. The tap itself can move the focus
    /// there, which the next frame shows.
    pub(super) fn touch_keyboard_follows_tap(self: &Rc<Self>, position: Point<Pixels>) {
        if !self.open_touch_keyboard_at(position) {
            self.state.touch_keyboard.tap.set(Some(position));
            self.request_vsync_frame();
        }
    }

    pub(super) fn touch_keyboard_follows_frame(self: &Rc<Self>) {
        if let Some(position) = self.state.touch_keyboard.tap.take() {
            self.open_touch_keyboard_at(position);
        }
    }

    fn open_touch_keyboard_at(self: &Rc<Self>, position: Point<Pixels>) -> bool {
        let opens = self.with_input_handler(|field| field.accepts_text_at(position)) == Some(true);
        if opens {
            self.request_touch_keyboard(true);
        }
        opens
    }

    /// The keyboard goes with the last text field that had the focus.
    pub(super) fn touch_keyboard_follows_focus(self: &Rc<Self>, change: TextInputStateChange) {
        if matches!(change, TextInputStateChange::FocusLost) {
            self.touch_keyboard_later(|window| {
                // A password field takes keys and no text input, so it still has a handler.
                if window.state.touch_keyboard.asked.get()
                    && window.with_input_handler(|_| ()).is_none()
                {
                    window.request_touch_keyboard(false);
                }
            });
        }
    }

    /// Reports where the keyboard is from now on. A window that no finger touches doesn't need it.
    pub(super) fn listen_to_touch_keyboard(self: &Rc<Self>) {
        let keyboard = &self.state.touch_keyboard;
        // The calls to Windows can handle messages of this window while they wait.
        if keyboard.listens.replace(true) {
            return;
        }
        let (changes, mut areas) = mpsc::unbounded();
        let Some((pane, cookie, area)) = listen(self.hwnd, changes).log_err() else {
            return;
        };
        let window = Rc::downgrade(self);
        let changes = self.resources.executor.spawn(async move {
            while let Some(area) = areas.next().await {
                let Some(window) = window.upgrade() else {
                    return;
                };
                window.touch_keyboard_moved(area);
            }
        });
        keyboard.listener.set(Some(KeyboardListener {
            pane,
            cookie,
            _changes: changes,
        }));
        self.touch_keyboard_moved(area);
    }

    fn touch_keyboard_moved(&self, area: Option<RECT>) {
        let before = self.touch_keyboard_insets();
        self.state.touch_keyboard.area.set(area);
        let insets = self.touch_keyboard_insets();
        if insets != before {
            self.state
                .callbacks
                .insets_changed
                .with(|callback| callback(insets));
        }
    }

    pub(super) fn touch_keyboard_insets(&self) -> WindowInsets {
        let mut insets = WindowInsets::default();
        if let Some(area) = self.state.touch_keyboard.area.get()
            && let Some(keyboard) = self.client_bounds(area)
        {
            let window = Bounds::new(Point::default(), self.state.content_size());
            insets.ime.bottom = WindowInsets::keyboard_height(window, keyboard, LARGEST_GAP);
        }
        insets
    }

    fn client_bounds(&self, area: RECT) -> Option<Bounds<Pixels>> {
        let scale = self.state.scale_factor.get();
        let corner = |x, y| {
            let mut corner = POINT { x, y };
            // SAFETY: The point is writable. The call fails when the window is gone.
            unsafe { ScreenToClient(self.hwnd, &mut corner) }
                .as_bool()
                .then(|| logical_point(corner.x as f32, corner.y as f32, scale))
        };
        Some(Bounds::from_corners(
            corner(area.left, area.top)?,
            corner(area.right, area.bottom)?,
        ))
    }
}

fn input_pane(window: HWND) -> Result<InputPane> {
    let panes = factory::<InputPane, IInputPaneInterop>()?;
    // SAFETY: The window belongs to this thread and is alive.
    unsafe { panes.GetForWindow(window) }
}

fn listen(
    window: HWND,
    changes: mpsc::UnboundedSender<Option<RECT>>,
) -> Result<(IFrameworkInputPane, u32, Option<RECT>)> {
    let handler: IFrameworkInputPaneHandler = KeyboardChanges(changes).into();
    // SAFETY: COM runs on this thread, which owns the window. The pane keeps the handler alive.
    unsafe {
        let pane: IFrameworkInputPane =
            CoCreateInstance(&FrameworkInputPane, None, CLSCTX_INPROC_SERVER)?;
        let cookie = pane.AdviseWithHWND(window, &handler)?;
        let area = pane.Location().ok().filter(|area| *area != RECT::default());
        Ok((pane, cookie, area))
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::{WindowsPlatform, window::tests::inspect_window_on};
    use gpui::{
        App, AsyncWindowContext, Context, FocusHandle, InputHandler, InteractiveElement as _,
        IntoElement, ParentElement as _, PlatformInputHandler, Render, Role,
        StatefulInteractiveElement as _, Styled as _, UTF16Selection, Window, WindowBounds, canvas,
        div,
    };
    use std::{
        cell::RefCell,
        ops::Range,
        time::{Duration, Instant},
    };
    use windows::Win32::{
        Foundation::{ERROR_NOT_READY, WPARAM},
        Graphics::{Dwm::DwmFlush, Gdi::ClientToScreen},
        UI::{
            Input::Pointer::*,
            WindowsAndMessaging::{PT_TOUCH, SW_SHOW, SendMessageW, WindowFromPoint},
        },
    };

    pub(in crate::window) struct Field(pub Bounds<Pixels>);

    impl InputHandler for Field {
        fn selected_text_range(
            &mut self,
            _: bool,
            _: &mut Window,
            _: &mut App,
        ) -> Option<UTF16Selection> {
            None
        }

        fn marked_text_range(&mut self, _: &mut Window, _: &mut App) -> Option<Range<usize>> {
            None
        }

        fn text_for_range(
            &mut self,
            _: Range<usize>,
            _: &mut Option<Range<usize>>,
            _: &mut Window,
            _: &mut App,
        ) -> Option<String> {
            None
        }

        fn replace_text_in_range(
            &mut self,
            _: Option<Range<usize>>,
            _: &str,
            _: &mut Window,
            _: &mut App,
        ) {
        }

        fn replace_and_mark_text_in_range(
            &mut self,
            _: Option<Range<usize>>,
            _: &str,
            _: Option<Range<usize>>,
            _: &mut Window,
            _: &mut App,
        ) {
        }

        fn unmark_text(&mut self, _: &mut Window, _: &mut App) {}

        fn bounds_for_range(
            &mut self,
            _: Range<usize>,
            _: &mut Window,
            _: &mut App,
        ) -> Option<Bounds<Pixels>> {
            None
        }

        fn character_index_for_point(
            &mut self,
            _: Point<Pixels>,
            _: &mut Window,
            _: &mut App,
        ) -> Option<usize> {
            None
        }

        fn element_bounds(&mut self, _: &mut Window, _: &mut App) -> Option<Bounds<Pixels>> {
            Some(self.0)
        }
    }

    fn with_window(
        test: impl AsyncFnOnce(&mut AsyncWindowContext, Rc<WindowsWindowInner>) + 'static,
    ) -> anyhow::Result<()> {
        let platform = Rc::new(WindowsPlatform::for_window_tests()?);
        inspect_window_on(
            platform.clone(),
            WindowBounds::Windowed,
            None,
            async move |cx, hwnd, _| {
                let inner = platform.window_for_test(hwnd).unwrap();
                inner.state.touch_keyboard.requests.replace(Some(vec![]));
                test(cx, inner).await;
            },
        )
    }

    #[test]
    fn windows_touch_keyboard_reports_how_much_it_covers() -> anyhow::Result<()> {
        with_window(async |_, inner| {
            inner.state.scale_factor.set(1.5);
            let client = inner.state.client_size.get();
            let (width, height) = (i32::from(client.width), i32::from(client.height));
            let mut origin = POINT::default();
            // SAFETY: The window is alive and the point is writable.
            assert!(unsafe { ClientToScreen(inner.hwnd, &mut origin) }.as_bool());
            let area = |top: i32, bottom: i32| {
                Some(RECT {
                    left: origin.x + 10,
                    top: origin.y + top,
                    right: origin.x + width - 10,
                    bottom: origin.y + bottom,
                })
            };
            let reports = Rc::new(RefCell::new(vec![]));
            let reported = reports.clone();
            inner
                .state
                .callbacks
                .insets_changed
                .set(Box::new(move |insets| {
                    reported.borrow_mut().push(insets.ime.bottom.round())
                }));
            for (area, covered) in [
                (area(height - 90, height + 40), px(60.)),
                (area(height - 90, height - 36), px(60.)),
                (area(height - 120, height), px(80.)),
                (area(height - 200, height - 100), px(0.)),
                (area(height, height + 100), px(0.)),
                (area(height - 90, height), px(60.)),
                (None, px(0.)),
            ] {
                inner.touch_keyboard_moved(area);
                assert_eq!(inner.touch_keyboard_insets().ime.bottom.round(), covered);
            }
            assert_eq!(reports.take(), [60., 80., 0., 60., 0.].map(px));
        })
    }

    #[test]
    fn windows_touch_keyboard_goes_with_the_last_text_field() -> anyhow::Result<()> {
        with_window(async |cx, inner| {
            let requests = async |change| {
                inner.touch_keyboard_follows_focus(change);
                cx.foreground_executor().spawn(async {}).await;
                inner.state.touch_keyboard.requests.replace(Some(vec![]))
            };
            let lost = || TextInputStateChange::FocusLost;
            assert_eq!(requests(lost()).await, Some(vec![]), "nobody asked for it");

            inner.request_touch_keyboard(true);
            let change = TextInputStateChange::SelectionChanged;
            assert_eq!(requests(change).await, Some(vec![true]));

            let password =
                PlatformInputHandler::new(cx.clone(), Box::new(Field(Bounds::default())));
            inner.state.callbacks.input_handler.set(password);
            assert_eq!(
                requests(lost()).await,
                Some(vec![]),
                "a field that takes keys"
            );

            inner.state.callbacks.input_handler.take();
            assert_eq!(requests(lost()).await, Some(vec![false]));
            assert_eq!(requests(lost()).await, Some(vec![]), "it is gone already");
        })
    }

    struct Form(FocusHandle);

    impl Render for Form {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let focus = self.0.clone();
            div()
                .id("field")
                .size_full()
                .role(Role::TextInput)
                .track_focus(&self.0)
                .child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, _, window, cx| window.handle_input(&focus, Field(bounds), cx),
                    )
                    .size_full(),
                )
        }
    }

    /// Taps with a finger at a point of the screen.
    fn inject_tap(at: POINT) -> anyhow::Result<()> {
        // SAFETY: The samples are initialized and live through the calls.
        unsafe { InitializeTouchInjection(1, TOUCH_FEEDBACK_NONE)? };
        for flags in [
            POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT | POINTER_FLAG_DOWN,
            POINTER_FLAG_UP,
        ] {
            let sample = POINTER_TOUCH_INFO {
                pointerInfo: POINTER_INFO {
                    pointerType: PT_TOUCH,
                    pointerFlags: flags,
                    ptPixelLocation: at,
                    ..Default::default()
                },
                ..Default::default()
            };
            let deadline = Instant::now() + Duration::from_secs(5);
            // SAFETY: As above.
            while let Err(error) = unsafe { InjectTouchInput(&[sample]) } {
                anyhow::ensure!(
                    error.code() == ERROR_NOT_READY.to_hresult() && Instant::now() < deadline,
                    error
                );
            }
        }
        Ok(())
    }

    #[test]
    #[ignore = "taps on the interactive desktop, with no real keyboard attached or the touch keyboard set to Always"]
    fn windows_touch_keyboard_opens_for_a_tap_and_goes_with_the_focus() -> anyhow::Result<()> {
        use crate::messages::WM_GPUI_FORCE_UPDATE_WINDOW;

        let platform = Rc::new(WindowsPlatform::for_window_tests()?);
        inspect_window_on(
            platform.clone(),
            WindowBounds::Windowed,
            None,
            async move |cx, hwnd, _| {
                let inner = platform.window_for_test(hwnd).unwrap();
                inner.show_window(SW_SHOW);
                cx.update(|window, cx| {
                    window.replace_root(cx, |_, cx| Form(cx.focus_handle()));
                    window.draw(cx).clear(cx);
                })?;
                // Nothing asks a test window for frames.
                let frame = || {
                    let validation = WPARAM(inner.resources.validation_number);
                    // SAFETY: The test owns this live window on its UI thread.
                    unsafe {
                        SendMessageW(hwnd, WM_GPUI_FORCE_UPDATE_WINDOW, Some(validation), None);
                        DwmFlush()
                    }
                };
                frame()?;
                let mut at = POINT { x: 100, y: 170 };
                // SAFETY: The window is alive and the point is writable.
                unsafe {
                    ClientToScreen(hwnd, &mut at).ok()?;
                    anyhow::ensure!(
                        WindowFromPoint(at) == hwnd,
                        "another window covers the test"
                    );
                }
                let keyboard = &inner.state.touch_keyboard;
                let shown = async |shown: bool| {
                    let deadline = Instant::now() + Duration::from_secs(5);
                    while keyboard.area.get().is_some() != shown && Instant::now() < deadline {
                        cx.background_executor()
                            .timer(Duration::from_millis(20))
                            .await;
                    }
                    keyboard.area.get().is_some() == shown
                };
                cx.background_executor()
                    .dedicated_executor()
                    .spawn(async move { inject_tap(at) })
                    .await?;
                anyhow::ensure!(shown(true).await, "the keyboard did not open");
                cx.background_executor().timer(Duration::from_secs(1)).await;
                anyhow::ensure!(keyboard.area.get().is_some(), "the keyboard did not stay");
                cx.clone().update(|window, cx| window.blur(cx))?;
                frame()?;
                anyhow::ensure!(shown(false).await, "the keyboard did not go");
                Ok(())
            },
        )
        .and_then(|result| result)
    }
}
