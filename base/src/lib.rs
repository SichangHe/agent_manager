//! The modules of amh that need no other part of it. Apart, so that an edit elsewhere does not compile them again; a module moves here once it uses nothing from `../src`.

// Inside amhd, standard error belongs to the request being served; `eprintln!` everywhere goes through it.
#[macro_export]
macro_rules! eprintln {
    ($($arg:tt)*) => {
        $crate::request::err(&format!($($arg)*))
    };
}

pub mod agent_files;
pub mod agent_history;
pub mod docx;
pub mod flagged;
pub mod pending_id;
pub mod guest_files;
pub mod guest_history;
pub mod history;
pub mod http;
pub mod pdf;
pub mod quota;
pub mod quota_apikey;
pub mod quota_core;
pub mod quota_pace;
pub mod quota_tokens;
pub mod reading;
pub mod request;
pub mod secrets;
pub mod settings;
pub mod shared;
pub mod taskfile;
