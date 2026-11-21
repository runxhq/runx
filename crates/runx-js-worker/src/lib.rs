//! Authority-free deterministic JavaScript engine for runx.

/// Exact shared host/worker wire contract; this is an alias, not a second
/// protocol definition.
pub use runx_contracts::javascript_worker as protocol;

mod engine;
mod limits;
mod server;

pub use server::serve;

/// The exact compact JSON wire size, without allocating a serialized copy.
fn json_size(value: &impl serde::Serialize) -> serde_json::Result<usize> {
    let mut count = Counted(0);
    serde_json::to_writer(&mut count, value)?;
    Ok(count.0)
}

struct Counted(usize);

impl std::io::Write for Counted {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 = self.0.saturating_add(bytes.len());
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
