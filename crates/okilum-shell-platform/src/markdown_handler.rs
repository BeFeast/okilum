//! Per-user Open With registration, owned by the Velopack install lifecycle.
//! Never set .md's default value or modify Explorer UserChoice.
pub fn install() {
    // Same commands as startup repair (#3318). The hook stays the install path.
    let Ok(executable) = std::env::current_exe() else {
        return;
    };
    okilum_core::markdown_registration::install(&executable);
}
