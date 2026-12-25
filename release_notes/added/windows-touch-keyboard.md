gpui_platform_windows: A tap with a finger on a text field opens the on-screen
keyboard. `Window::request_virtual_keyboard` and
`Window::dismiss_virtual_keyboard` open and close it too, and `Window::insets`
reports how much of the window it covers. Windows keeps the keyboard open only
if the focused element has an accessible text role, such as `Role::TextInput`.
