gpui, gpui_renderer_wgpu: Add `EffectStep::Program`, a draw of a
`BackdropEffect` whose WGSL the app generates while it runs, with instances.
`Window::prepare_backdrop_effect` builds what an effect needs in the background
and says whether it is ready, so that the app can paint something else until
then or if it fails. What was built from an `EffectProgram` is freed with it.
wgpu with Vulkan and Direct3D 11 do this, elsewhere the answer is
`EffectState::Failed`. A `match` on every kind of `EffectStep` needs an arm for
the new one.
