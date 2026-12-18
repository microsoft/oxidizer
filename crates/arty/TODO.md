# Upstream many_cpus improvements

The `many_cpus` fake platform in `folo-rs/folo` retains the
`ThreadId` of every thread passed to
`packages/many_cpus_impl/src/fake/platform.rs` in
`FakePlatform::pin_current_thread_to`.
It does not remove an exited thread.
This retention prevents safe process-wide caching of a fake hardware
value in Arty.
Arty uses the process-wide `SystemHardware::current()` cache in production
and Miri.
Explicit fake processor sets remain in placement and topology tests.

An optional improvement is lazy singleton iteration in
`ProcessorSet::decompose()`.
Lazy iteration would avoid cloning every processor before Arty selects a
small requested worker count.
