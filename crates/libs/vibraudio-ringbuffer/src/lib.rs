mod frame_ring;
// Legacy сэмпловое кольцо: заменяется `frame_ring` и удаляется в фазе 2.
#[allow(clippy::mut_from_ref, clippy::new_without_default)]
mod inner;
#[allow(clippy::mut_from_ref, clippy::new_without_default)]
mod reader;
#[allow(clippy::mut_from_ref, clippy::new_without_default)]
mod writer;

pub use frame_ring::{Consumer, Producer, RingError, frame_ring, frame_ring_with};
pub use reader::BufferReader;
use vibraudio_core::sample::Sample;
pub use writer::BufferWriter;

pub fn create_pair<const N: usize, S: Sample>() -> (BufferWriter<N, S>, BufferReader<N, S>) {
    let writer = BufferWriter::new();
    let reader = writer.reader();
    (writer, reader)
}
