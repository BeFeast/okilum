#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

// Keep transient native frame allocations local to the rendering thread.
#[cfg(target_os = "linux")]
#[global_allocator]
static NATIVE_ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() {
    okilum_shell::run();
}
