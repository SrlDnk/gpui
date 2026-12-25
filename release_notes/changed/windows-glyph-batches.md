gpui_platform_windows: Draw emoji, letters and Chinese characters several times
faster when they show up for the first time. DirectWrite now rasterizes new
glyphs, and all layers of an emoji, together instead of one by one.
