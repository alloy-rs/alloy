//! Serialization for Geth's flatCallTracer payload, using the public Parity frame model.

use crate::parity::{Action, LocalizedTransactionTrace, TraceOutput};
use alloy_primitives::{Address, Bytes, B256};
use serde::{Serialize, Serializer};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Frame<'a> {
    #[serde(flatten)]
    action: &'a Action,
    block_hash: Option<B256>,
    block_number: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Output<'a>>,
    subtraces: usize,
    trace_address: &'a [usize],
    transaction_hash: Option<B256>,
    transaction_position: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Output<'a> {
    #[serde(with = "alloy_serde::quantity")]
    gas_used: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    address: Option<Address>,
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<&'a Bytes>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output: Option<&'a Bytes>,
}

impl<'a> From<&'a LocalizedTransactionTrace> for Frame<'a> {
    fn from(frame: &'a LocalizedTransactionTrace) -> Self {
        let trace = &frame.trace;
        let result = trace.result.as_ref().map(|result| {
            let (gas_used, address, code, output) = match result {
                TraceOutput::Create(v) => (v.gas_used, Some(v.address), Some(&v.code), None),
                TraceOutput::Call(v) if trace.action.is_create() => {
                    (v.gas_used, None, Some(&v.output), None)
                }
                TraceOutput::Call(v) => (v.gas_used, None, None, Some(&v.output)),
            };
            Output { gas_used, address, code, output }
        });
        Self {
            action: &trace.action,
            block_hash: frame.block_hash,
            block_number: frame.block_number.unwrap_or_default(),
            error: trace.error.as_deref(),
            result,
            subtraces: trace.subtraces,
            trace_address: &trace.trace_address,
            transaction_hash: frame.transaction_hash,
            transaction_position: frame.transaction_position.unwrap_or_default(),
        }
    }
}

pub(super) fn serialize<S: Serializer>(
    frames: &[LocalizedTransactionTrace],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(frames.iter().map(Frame::from))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        geth::{call::FlatCallFrame, GethTrace, MuxFrame},
        parity::TransactionTrace,
    };

    #[test]
    fn geth_flat_call_tracer_round_trips_reverted_create2_and_exceptional_halt() {
        // Captured with debug_traceCall at go-ethereum 849a9dfaabc9875c506b10bde7d0c64a3bfa26af.
        let captured = include_str!("../../test_data/flat_call_tracer/reverted_create2.json");
        let trace: GethTrace = serde_json::from_str(captured).unwrap();
        let GethTrace::FlatCallTracer(frames) = &trace else { panic!("expected flatCallTracer") };
        let direct: FlatCallFrame = serde_json::from_str(captured).unwrap();
        assert_eq!(&direct, frames);
        assert!(frames[0].trace.result.is_none());
        // Parity exposes the same reverted creation bytes as call output.
        assert_eq!(serde_json::to_value(frames).unwrap()[1]["result"]["output"], "0xab");
        let expected: serde_json::Value = serde_json::from_str(captured).unwrap();
        let mux: MuxFrame =
            serde_json::from_value(serde_json::json!({ "flatCallTracer": expected })).unwrap();
        assert_eq!(mux.0.values().next(), Some(&trace));
        assert_eq!(serde_json::to_value(trace).unwrap(), expected);
    }

    #[test]
    fn missing_result_and_context_have_geth_defaults() {
        let mut frame = LocalizedTransactionTrace {
            trace: TransactionTrace::default(),
            block_hash: None,
            block_number: None,
            transaction_hash: None,
            transaction_position: None,
        };
        frame.trace.error = Some("invalid opcode: INVALID".into());
        let value = serde_json::to_value(GethTrace::FlatCallTracer(vec![frame])).unwrap();
        let object = value[0].as_object().unwrap();
        assert!(!object.contains_key("result"));
        assert_eq!(object["blockHash"], serde_json::Value::Null);
        assert_eq!(object["transactionPosition"], 0);
        assert_eq!(object["blockNumber"], 0);
    }
}
