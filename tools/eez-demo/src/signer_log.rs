//! The last window the EEZ proof signer signed, read from its service logs.

use serde::Serialize;
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Window {
    pub from_block: u64,
    pub to_block: u64,
    pub at: String,
}

/// Finds the latest `window_signed` event in `kurtosis service logs` output.
pub fn last_window(logs: &str) -> Option<Window> {
    logs.lines().rev().find_map(|line| {
        let event: Value = serde_json::from_str(&line[line.find('{')?..]).ok()?;
        let fields = event.get("fields")?;
        if fields.get("event_name")? != "eez.proof_signer.window_signed" {
            return None;
        }
        Some(Window {
            from_block: fields.get("validated_from_block")?.as_u64()?,
            to_block: fields.get("validated_to_block")?.as_u64()?,
            at: event.get("timestamp")?.as_str()?.to_owned(),
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_the_latest_signed_window() {
        let logs = concat!(
            r#"[eez-proof-signer] {"timestamp":"t1","fields":{"event_name":"eez.proof_signer.window_signed","validated_from_block":1,"validated_to_block":6}}"#,
            "\n",
            r#"[eez-proof-signer] {"timestamp":"t2","fields":{"event_name":"eez.proof_signer.window_signed","validated_from_block":7,"validated_to_block":12}}"#,
            "\n",
            r#"[eez-proof-signer] {"timestamp":"t3","fields":{"event_name":"eez.proof_signer.block_validated","number":13}}"#,
            "\nnot json {\n",
        );
        assert_eq!(
            last_window(logs),
            Some(Window {
                from_block: 7,
                to_block: 12,
                at: "t2".to_owned(),
            })
        );
        assert_eq!(last_window("nothing"), None);
    }
}
