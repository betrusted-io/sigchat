use rkyv::{Archive, Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

#[allow(dead_code)]
#[derive(Archive, Serialize, Deserialize, Debug)]
pub enum TrustMode {
    OnFirstUse,
    Always,
    Never,
}

impl fmt::Display for TrustMode {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{:?}", self)
    }
}

impl FromStr for TrustMode {
    type Err = ();

    fn from_str(input: &str) -> Result<TrustMode, Self::Err> {
        match input {
            "OnFirstUse" => Ok(TrustMode::OnFirstUse),
            "Always" => Ok(TrustMode::Always),
            "Never" => Ok(TrustMode::Never),
            _ => Err(()),
        }
    }
}
