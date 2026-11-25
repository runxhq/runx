use std::io::{BufReader, Read};
use std::sync::mpsc;

use runx_contracts::javascript_worker::{PROTOCOL_VERSION, WorkerResponse, read_frame_payload};
use serde::Deserialize;

pub(super) type WorkerFrameResult = Result<WorkerResponse, String>;

pub(super) fn read_responses(
    stdout: impl Read,
    responses: mpsc::SyncSender<WorkerFrameResult>,
    frame_bytes: usize,
) {
    let mut reader = BufReader::new(stdout);
    let mut payload = Vec::new();
    loop {
        let result = match read_frame_payload(&mut reader, frame_bytes, &mut payload) {
            Ok(true) => decode(&payload),
            Ok(false) => Err(
                "deterministic JavaScript worker exited without completing its invocation"
                    .to_owned(),
            ),
            Err(error) => Err(format!(
                "deterministic JavaScript worker protocol failed: {error}"
            )),
        };
        if payload.capacity() > 64 * 1024 {
            payload = Vec::new();
        }
        let terminal = result.is_err();
        // The protocol has one outstanding request. An unsolicited response
        // cannot be allowed to grow an idle worker's host-side queue.
        if responses.try_send(result).is_err() || terminal {
            return;
        }
    }
}

fn decode(payload: &[u8]) -> WorkerFrameResult {
    #[derive(Deserialize)]
    struct Header {
        protocol_version: Option<u64>,
    }
    fn mismatch(actual: Option<u64>) -> String {
        let actual = actual.map_or_else(|| "missing".to_owned(), |value| value.to_string());
        format!(
            "deterministic JavaScript worker protocol version mismatch: expected {PROTOCOL_VERSION}, got {actual}"
        )
    }
    match serde_json::from_slice::<WorkerResponse>(payload) {
        Ok(response) => {
            let version = match &response {
                WorkerResponse::Ready {
                    protocol_version, ..
                }
                | WorkerResponse::Result {
                    protocol_version, ..
                }
                | WorkerResponse::Passed {
                    protocol_version, ..
                }
                | WorkerResponse::OutputPart {
                    protocol_version, ..
                }
                | WorkerResponse::Failure {
                    protocol_version, ..
                } => *protocol_version,
            };
            if version == PROTOCOL_VERSION {
                Ok(response)
            } else {
                Err(mismatch(Some(u64::from(version))))
            }
        }
        Err(error) => match serde_json::from_slice::<Header>(payload) {
            Ok(header) if header.protocol_version != Some(u64::from(PROTOCOL_VERSION)) => {
                Err(mismatch(header.protocol_version))
            }
            _ => Err(format!(
                "deterministic JavaScript worker protocol failed: {error}"
            )),
        },
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::sync::mpsc;

    use runx_contracts::javascript_worker::{
        DEFAULT_IO_BYTES, PROTOCOL_VERSION, frame_bytes, write_frame,
    };
    use serde_json::json;

    use super::read_responses;

    #[test]
    fn rejects_a_stale_worker_before_decoding_its_response_shape()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut frame = Vec::new();
        write_frame(
            &mut frame,
            &json!({
                "type": "failure",
                "protocol_version": PROTOCOL_VERSION - 1,
                "invocation_id": null,
                "code": "invalid_protocol",
                "message": "old worker",
                "discard_worker": true
            }),
            frame_bytes(DEFAULT_IO_BYTES),
        )?;
        let (sender, receiver) = mpsc::sync_channel(1);

        read_responses(Cursor::new(frame), sender, frame_bytes(DEFAULT_IO_BYTES));

        let error = receiver
            .recv()?
            .err()
            .ok_or("stale worker response did not fail")?;
        assert!(error.contains("protocol version mismatch"));
        assert!(error.contains(&format!("expected {PROTOCOL_VERSION}")));
        Ok(())
    }
}
