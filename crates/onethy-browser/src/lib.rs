pub mod backend;
pub mod bookmarks;
pub mod cdp;
pub mod cef;
pub mod events;
pub mod frames;
pub mod history;
pub mod permissions;
pub mod profiles;
pub mod runtime;
pub mod session;
pub mod tabs;

pub use backend::{BackendCapabilities, BrowserBackend, InputEvent, NavigationAction, TabSnapshot};
pub use bookmarks::{Bookmark, BookmarksStore, LocalPort};
pub use cdp::{CdpMultiplexer, ElementRef, SnapshotResult};
pub use cef::engine::CefBackend;
pub use cef::provision::{
    BrowserManifest, EngineProvisioner, InstallProgress, InstallStage, ManifestArtifact,
    ProvisionStatus,
};
pub use events::{
    AuthPrompt, BrowserEvent, ConsoleEntry, ControlMode, DialogPrompt, HandoffRequest,
    NetworkEntry, PermissionPrompt, PickedElement,
};
pub use frames::{
    decode_binary_frame, encode_binary_frame, BrowserFrame, FrameBuffer, FrameHeader, PixelFormat,
    FRAME_PROTOCOL_VERSION,
};
pub use history::{HistoryEntry, HistoryStore};
pub use permissions::{
    sanitize_upload_paths, validate_navigation_url, NavigationActor, PermissionDecisionEntry,
    PermissionsStore, SitePermission, MAX_UPLOAD_BYTES, MAX_UPLOAD_FILES,
};
pub use profiles::{BrowserProfile, ProfileManager};
pub use runtime::{BrowserMetrics, BrowserRuntime, BrowserStatus, ViewportConfig};
pub use session::{BrowserSession, SessionManager};
pub use tabs::{TabState, TabStore};

use thiserror::Error;

#[derive(Debug, Error)]
pub enum BrowserError {
    #[error("browser engine not installed: {0}")]
    NotInstalled(String),
    #[error("browser engine not initialized")]
    NotInitialized,
    #[error("browser I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("browser transport disconnected: {0}")]
    Disconnected(String),
    #[error("browser protocol error: {0}")]
    Protocol(String),
    #[error("browser CDP error ({method}): {message}")]
    Cdp { method: String, message: String },
    #[error("browser timeout: {0}")]
    Timeout(String),
    #[error("unknown browser tab: {0}")]
    TabNotFound(u64),
    #[error("unknown browser session: {0}")]
    SessionNotFound(String),
    #[error("unknown browser profile: {0}")]
    ProfileNotFound(String),
    #[error("security policy blocked operation: {0}")]
    SecurityDenied(String),
    #[error("invalid argument: {0}")]
    InvalidInput(String),
    #[error("control mode denied operation: {0}")]
    ControlDenied(String),
    #[error("browser provisioning error: {0}")]
    Provision(String),
}

pub type BrowserResult<T> = Result<T, BrowserError>;
