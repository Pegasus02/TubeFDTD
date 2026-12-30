//! Review contract, no implementation or runtime dependencies.
//! Import via #[path] or include this module in each independent crate.
//! Each String is one complete UTF-8 JSON envelope without trailing LF.
pub const WIRE_VERSION: u32 = 2;
pub const SCENE_SCHEMA: &str = "tube-scene/2.0";
pub trait Port: Send {
    /// Nonblocking enqueue. Err is a local transport error only.
    fn send(&mut self, request: String) -> Result<(), String>;
    /// Nonblocking FIFO. None means no event yet.
    fn poll(&mut self) -> Option<String>;
}
