//! Client identification: <https://github.com/ethereum/execution-apis/blob/main/src/engine/identification.md>

use alloc::string::String;

/// This enum defines a standard for specifying a client with just two letters. Clients teams which
/// have a code reserved in this list MUST use this code when identifying themselves.
///
/// Clients must accept any two-letter code, so codes not reserved in the list parse as unknown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ClientCode {
    /// Besu
    BU,
    /// Caplin
    CN,
    /// EthereumJS
    EJ,
    /// Erigon
    EG,
    /// ethrex
    EX,
    /// Geth, go-ethereum
    GE,
    /// Grandine
    GR,
    /// ethlambda
    LA,
    /// Lighthouse
    LH,
    /// Lodestar
    LS,
    /// Nethermind
    NM,
    /// Nimbus consensus layer client
    NB,
    /// Nimbus execution layer client
    NE,
    /// Trin Execution
    TE,
    /// Teku
    TK,
    /// Prysm
    PM,
    /// Reth
    RH,
    /// A two-letter code that is not reserved in the list, e.g. `XX`.
    Unknown(&'static str),
}

/// ASCII letters accepted in a client code.
const LETTERS: &[u8; 52] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// Every pair of ASCII letters, so that an unreserved code can be kept as `&'static str`.
const LETTER_PAIRS: &str = {
    const BYTES: [u8; 52 * 52 * 2] = {
        let mut bytes = [0; 52 * 52 * 2];
        let mut i = 0;
        while i < 52 * 52 {
            bytes[2 * i] = LETTERS[i / 52];
            bytes[2 * i + 1] = LETTERS[i % 52];
            i += 1;
        }
        bytes
    };
    match core::str::from_utf8(&BYTES) {
        Ok(pairs) => pairs,
        Err(_) => panic!("ASCII letters are valid UTF-8"),
    }
};

impl ClientCode {
    /// Returns the client identifier as str.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::BU => "BU",
            Self::CN => "CN",
            Self::EJ => "EJ",
            Self::EG => "EG",
            Self::EX => "EX",
            Self::GE => "GE",
            Self::GR => "GR",
            Self::LA => "LA",
            Self::LH => "LH",
            Self::LS => "LS",
            Self::NM => "NM",
            Self::NB => "NB",
            Self::NE => "NE",
            Self::TE => "TE",
            Self::TK => "TK",
            Self::PM => "PM",
            Self::RH => "RH",
            Self::Unknown(code) => code,
        }
    }

    /// Returns the human readable client name for the given code.
    pub const fn client_name(&self) -> &'static str {
        match self {
            Self::BU => "Besu",
            Self::CN => "Caplin",
            Self::EJ => "EthereumJS",
            Self::EG => "Erigon",
            Self::EX => "ethrex",
            Self::GE => "Geth",
            Self::GR => "Grandine",
            Self::LA => "ethlambda",
            Self::LH => "Lighthouse",
            Self::LS => "Lodestar",
            Self::NM => "Nethermind",
            Self::NB => "Nimbus",
            Self::NE => "Nimbus EL",
            Self::TE => "Trin Execution",
            Self::TK => "Teku",
            Self::PM => "Prysm",
            Self::RH => "Reth",
            Self::Unknown(_) => "Unknown",
        }
    }
}

impl core::str::FromStr for ClientCode {
    type Err = strum::ParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "BU" => Self::BU,
            "CN" => Self::CN,
            "EJ" => Self::EJ,
            "EG" => Self::EG,
            "EX" => Self::EX,
            "GE" => Self::GE,
            "GR" => Self::GR,
            "LA" => Self::LA,
            "LH" => Self::LH,
            "LS" => Self::LS,
            "NM" => Self::NM,
            "NB" => Self::NB,
            "NE" => Self::NE,
            "TE" => Self::TE,
            "TK" => Self::TK,
            "PM" => Self::PM,
            "RH" => Self::RH,
            _ => {
                let position = |b: &u8| LETTERS.iter().position(|letter| letter == b);
                let [first, second] = s.as_bytes() else {
                    return Err(strum::ParseError::VariantNotFound);
                };
                let (Some(first), Some(second)) = (position(first), position(second)) else {
                    return Err(strum::ParseError::VariantNotFound);
                };
                let start = 2 * (first * 52 + second);
                Self::Unknown(&LETTER_PAIRS[start..start + 2])
            }
        })
    }
}

impl TryFrom<&str> for ClientCode {
    type Error = strum::ParseError;

    fn try_from(s: &str) -> Result<Self, Self::Error> {
        s.parse()
    }
}

impl From<ClientCode> for &'static str {
    fn from(code: ClientCode) -> Self {
        code.as_str()
    }
}

#[cfg(feature = "serde")]
impl serde::Serialize for ClientCode {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for ClientCode {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let code = <alloc::borrow::Cow<'_, str>>::deserialize(deserializer)?;
        code.parse().map_err(|_| {
            serde::de::Error::invalid_value(serde::de::Unexpected::Str(&code), &"two ASCII letters")
        })
    }
}

impl core::fmt::Display for ClientCode {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        self.as_str().fmt(f)
    }
}

/// Contains information which identifies a client implementation.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "camelCase"))]
pub struct ClientVersionV1 {
    /// Client code, e.g. GE for Geth
    pub code: ClientCode,
    /// Human-readable name of the client, e.g. Lighthouse or go-ethereum
    pub name: String,
    /// The version string of the current implementation e.g. v4.6.0 or 1.0.0-alpha.1 or
    /// 1.0.0+20130313144700
    pub version: String,
    /// first four bytes of the latest commit hash of this build e.g: `fa4ff922`
    pub commit: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use similar_asserts::assert_eq;

    #[test]
    #[cfg(feature = "serde")]
    fn client_id_serde() {
        let s = r#"{"code":"RH","name":"Reth","version":"v1.10.8","commit":"fa4ff922"}"#;
        let v: ClientVersionV1 = serde_json::from_str(s).unwrap();
        assert_eq!(v.code, ClientCode::RH);
        assert_eq!(v.name, "Reth");
        assert_eq!(serde_json::to_string(&v).unwrap(), s);
    }

    #[test]
    #[cfg(feature = "serde")]
    fn registered_client_codes_serde() {
        // Codes reserved in the execution-apis client code list.
        for code in ["CN", "EX", "LA", "NE"] {
            let s = format!(
                r#"{{"code":"{code}","name":"client","version":"v1.0.0","commit":"fa4ff922"}}"#
            );
            let v: ClientVersionV1 = serde_json::from_str(&s).unwrap();
            assert_eq!(v.code.as_str(), code);
            assert_eq!(serde_json::to_string(&v).unwrap(), s);
        }
    }

    #[test]
    fn unlisted_client_code_from_str() {
        assert_eq!("RH".parse::<ClientCode>().unwrap(), ClientCode::RH);
        assert_eq!("XX".parse::<ClientCode>().unwrap(), ClientCode::Unknown("XX"));
        assert_eq!(<&str>::from(ClientCode::Unknown("XX")), "XX");
        assert!("".parse::<ClientCode>().is_err());
        assert!("XXX".parse::<ClientCode>().is_err());
    }

    #[test]
    #[cfg(feature = "serde")]
    fn unlisted_client_code_serde() {
        // Clients must accept any two-letter code, even one not reserved in the list.
        let s = r#"{"code":"XX","name":"client","version":"v1.0.0","commit":"fa4ff922"}"#;
        let v: ClientVersionV1 = serde_json::from_str(s).unwrap();
        assert_eq!(v.code.as_str(), "XX");
        assert_eq!(serde_json::to_string(&v).unwrap(), s);

        assert_eq!(serde_json::from_str::<ClientCode>(r#""RH""#).unwrap(), ClientCode::RH);
        assert!(serde_json::from_str::<ClientCode>(r#""XXX""#).is_err());
        assert!(serde_json::from_str::<ClientCode>(r#""X1""#).is_err());
    }
}
