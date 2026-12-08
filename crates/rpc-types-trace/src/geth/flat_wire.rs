//! Serde for Geth's flatCallTracer payload, using the public Parity frame model.

use super::call::FlatCallFrame;
use crate::parity::{
    Action, CallOutput, CreateOutput, LocalizedTransactionTrace, TraceOutput, TransactionTrace,
};
use alloy_primitives::{Address, Bytes, B256};
use serde::{de, Deserialize, Deserializer, Serialize, Serializer};
use std::{borrow::Cow, fmt};

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Frame<'a> {
    #[serde(flatten)]
    action: Cow<'a, Action>,
    block_hash: Option<B256>,
    block_number: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<Cow<'a, str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Output>,
    subtraces: usize,
    trace_address: Cow<'a, [usize]>,
    transaction_hash: Option<B256>,
    transaction_position: Option<u64>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Output {
    #[serde(with = "alloy_serde::quantity")]
    gas_used: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    address: Option<Address>,
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<Bytes>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output: Option<Bytes>,
}

impl<'a> From<&'a LocalizedTransactionTrace> for Frame<'a> {
    fn from(frame: &'a LocalizedTransactionTrace) -> Self {
        let trace = &frame.trace;
        let result = trace.result.as_ref().map(|result| {
            let (gas_used, address, code, output) = match result {
                TraceOutput::Create(v) => (v.gas_used, Some(v.address), Some(v.code.clone()), None),
                TraceOutput::Call(v) if trace.action.is_create() => {
                    (v.gas_used, None, Some(v.output.clone()), None)
                }
                TraceOutput::Call(v) => (v.gas_used, None, None, Some(v.output.clone())),
            };
            Output { gas_used, address, code, output }
        });
        Self {
            action: Cow::Borrowed(&trace.action),
            block_hash: frame.block_hash,
            block_number: Some(frame.block_number.unwrap_or_default()),
            error: trace.error.as_deref().map(Cow::Borrowed),
            result,
            subtraces: trace.subtraces,
            trace_address: Cow::Borrowed(&trace.trace_address),
            transaction_hash: frame.transaction_hash,
            transaction_position: Some(frame.transaction_position.unwrap_or_default()),
        }
    }
}

impl Frame<'_> {
    fn into_trace<E: de::Error>(self) -> Result<LocalizedTransactionTrace, E> {
        let result = self
            .result
            .map(|v| {
                Ok(match (v.address, v.code, v.output) {
                    (Some(address), Some(code), _) => {
                        TraceOutput::Create(CreateOutput { gas_used: v.gas_used, address, code })
                    }
                    // The public trace model carries reverted creation data in a CallOutput.
                    (None, Some(code), None) if self.action.is_create() && self.error.is_some() => {
                        TraceOutput::Call(CallOutput { gas_used: v.gas_used, output: code })
                    }
                    (None, None, output) => TraceOutput::Call(CallOutput {
                        gas_used: v.gas_used,
                        output: output.unwrap_or_default(),
                    }),
                    (Some(_), None, _) => return Err(E::missing_field("code")),
                    _ => return Err(E::custom("unexpected code without a created address")),
                })
            })
            .transpose()?;
        Ok(LocalizedTransactionTrace {
            trace: TransactionTrace {
                action: self.action.into_owned(),
                error: self.error.map(Cow::into_owned),
                result,
                subtraces: self.subtraces,
                trace_address: self.trace_address.into_owned(),
            },
            block_hash: self.block_hash,
            block_number: self.block_number,
            transaction_hash: self.transaction_hash,
            transaction_position: self.transaction_position,
        })
    }
}

pub(super) fn serialize<S: Serializer>(
    frames: &[LocalizedTransactionTrace],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(frames.iter().map(Frame::from))
}

pub(super) fn deserialize<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<FlatCallFrame, D::Error> {
    struct Frames;

    impl<'de> de::Visitor<'de> for Frames {
        type Value = FlatCallFrame;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("an array of flat call frames")
        }

        fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut frames = Vec::new();
            while let Some(frame) = seq.next_element::<Frame<'_>>()? {
                frames.push(frame.into_trace()?);
            }
            Ok(frames)
        }
    }

    deserializer.deserialize_seq(Frames)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geth::GethTrace;
    use serde_json::json;

    #[test]
    fn reverted_creation_round_trips_and_parity_keeps_its_own_shape() {
        let frame = json!({
            "type":"create","action":{"from":Address::ZERO,"gas":"0x20","value":"0x0","init":"0x","creationMethod":"create2"},
            "result":{"code":"0xab","gasUsed":"0x10"},"error":"execution reverted","subtraces":0,"traceAddress":[],
            "blockNumber":1,"blockHash":null,"transactionHash":null,"transactionPosition":0
        });
        let value = json!([frame]);
        let trace: GethTrace = serde_json::from_value(value.clone()).unwrap();
        let GethTrace::FlatCallTracer(frames) = &trace else { panic!("expected flatCallTracer") };
        assert_eq!(serde_json::to_value(frames).unwrap()[0]["result"]["output"], "0xab");
        assert_eq!(serde_json::to_value(trace).unwrap(), value);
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
