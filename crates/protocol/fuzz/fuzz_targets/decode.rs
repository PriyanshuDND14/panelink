//! Hostile bytes into `decode_frame` and `StreamDecoder`: no panic, whatever
//! decodes survives a round trip, and chunking does not change the result.

#![no_main]

use libfuzzer_sys::fuzz_target;
use panelink_protocol::{Error, Message, StreamDecoder, VERSION, decode_frame};

fn check_frame(frame: &[u8]) {
    if let Ok(message) = decode_frame(frame) {
        let again = message.to_bytes().expect("a decoded message must encode");
        assert_eq!(decode_frame(&again), Ok(message));
    }
}

fn decode_stream(data: &[u8], chunk: usize) -> (Vec<Message>, Option<Error>) {
    let mut decoder = StreamDecoder::new();
    let mut messages = Vec::new();
    for part in data.chunks(chunk) {
        decoder.push(part);
        loop {
            match decoder.next_message() {
                Ok(Some(message)) => messages.push(message),
                Ok(None) => break,
                Err(e) => return (messages, Some(e)),
            }
        }
    }
    (messages, None)
}

fuzz_target!(|data: &[u8]| {
    check_frame(data);
    let Some((&first, rest)) = data.split_first() else {
        return;
    };
    // A valid header around the rest, so the payload decoders are reached
    // without the fuzzer having to discover the header each time.
    let mut frame = vec![b'P', b'L', VERSION, first];
    frame.extend_from_slice(&(rest.len() as u32).to_le_bytes());
    frame.extend_from_slice(rest);
    check_frame(&frame);
    for stream in [rest, &frame] {
        assert_eq!(
            decode_stream(stream, usize::from(first) + 1),
            decode_stream(stream, usize::MAX)
        );
    }
});
