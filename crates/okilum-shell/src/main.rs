#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

// Keep transient native frame allocations local to the rendering thread.
// `reader-test-support` links `reader_editor::work`'s metering allocator instead.
#[cfg(all(target_os = "linux", not(feature = "reader-test-support")))]
#[global_allocator]
static NATIVE_ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() {
    okilum_shell::run();
}
