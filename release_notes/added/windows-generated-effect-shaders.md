gpui_renderer_d3d11, gpui_platform_windows: Draw `EffectStep::Program`, a step
of a `BackdropEffect` whose WGSL the app generates while it runs.
`Window::prepare_backdrop_effect` answers on Windows as with Vulkan: the shader
is compiled in the background, and the answer says when it is ready or why it
fails. An effect with a generated shader that isn't ready is left out of the
frame and doesn't turn the other effects off.
