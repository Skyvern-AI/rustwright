// The trace recorder and HAR writer share the spool and archive writer.
#[allow(dead_code)]
pub(crate) mod archive;
#[allow(dead_code)]
pub(crate) mod files;

#[cfg(feature = "python")]
pub(crate) mod performance;
#[cfg(feature = "python")]
mod stream;

// The encoder step will supply encoded video packets.
#[allow(dead_code)]
pub(crate) mod webm;
