pub mod contracts;
pub mod diagnostics;
pub mod domain {
    pub mod identity;
    pub mod normalization;
}
pub mod logging {
    pub mod redaction;
    pub mod service;
}
pub mod persistence {
    pub mod atomic_write;
    pub mod recovery;
    pub mod legacy;
}
pub mod migration {
    pub mod first_run;
    pub mod keychain;
    pub mod legacy_readers;
}
pub mod runtime {
    pub mod gate5_smoke;
    pub mod preview_worker;
    pub mod shutdown;
    pub mod task_registry;
}
pub mod process {
    pub mod child;
    pub mod ytdlp_worker;
    pub mod executables;
    pub mod supervisor;
}
pub mod download {
    pub mod csv;
    pub mod coordinator;
    pub mod markers;
    pub mod promotion;
    pub mod search;
    pub mod sync;
    pub mod workflows;
}
pub mod state;
#[cfg(target_os = "macos")]
pub mod media_keys;
pub mod library {
    pub mod artwork;
    pub mod artwork_search;
    pub mod favorites;
    pub mod duplicates;
    pub mod index;
    pub mod mutations;
    pub mod metadata;
    pub mod reconcile;
    pub mod reference_repair;
    pub mod scanner;
    pub mod watch;
}
pub mod transfer {
    pub mod codec;
    pub mod planner;
    pub mod provider_index;
}
pub mod playback {
    pub mod backend;
    #[cfg(target_os = "macos")]
    pub mod backend_adapter;
    #[cfg(not(target_os = "macos"))]
    pub mod backend_stub;
    #[cfg(target_os = "macos")]
    pub mod opus;
    pub mod crossfade;
    pub mod clock;
    pub mod queue;
    pub mod statistics;
    pub mod recovery;
    pub mod sleep_timer;
}
pub mod discovery {
    pub mod service;
    pub mod artwork;
}
pub mod preview {
    pub mod assets;
    pub mod discover_mode;
    pub mod save;
    pub mod session;
}
pub mod platform { pub mod media_session; }
pub mod video {
    pub mod player;
    pub mod runtime;
    pub mod source;
    pub mod staging;
    pub mod stream;
}

#[cfg(test)]
pub mod test_support;

#[cfg(test)]
mod gate2_tests;
#[cfg(test)]
mod gate3_tests;
#[cfg(test)]
mod gate4_tests;
#[cfg(test)]
mod gate5_tests;
#[cfg(test)]
mod gate4_real_dl_test;
