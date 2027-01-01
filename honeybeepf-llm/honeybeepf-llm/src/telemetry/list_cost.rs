//! The cost of a call as its log line shows it.

use honeybeepf_llm_core::pricing::{Cost, Unpriced};
use std::fmt;

/// USD of a call's billed attempts at the price table's rates, and why any of them has no price.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ListCost {
    pub(super) usd: f64,
    unpriced: Option<Unpriced>,
}

impl ListCost {
    pub(super) fn plus(self, other: Self) -> Self {
        Self {
            usd: self.usd + other.usd,
            unpriced: self.unpriced.or(other.unpriced),
        }
    }
}

impl From<Result<Cost, Unpriced>> for ListCost {
    fn from(cost: Result<Cost, Unpriced>) -> Self {
        match cost {
            Ok(c) => Self {
                usd: c.input + c.cache_read + c.cache_write + c.output,
                unpriced: None,
            },
            Err(why) => Self {
                usd: 0.0,
                unpriced: Some(why),
            },
        }
    }
}

impl fmt::Display for ListCost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.usd > 0.0 || self.unpriced.is_none() {
            // Under half of the last digit shown, a cost would read as free.
            if self.usd > 0.0 && self.usd < 0.000_05 {
                f.write_str("<$0.0001")?;
            } else {
                write!(f, "${:.4}", self.usd)?;
            }
            if self.unpriced.is_some() {
                f.write_str(" + ")?;
            }
        }
        match self.unpriced {
            Some(why) => write!(f, "no price known ({})", why.as_str()),
            None => Ok(()),
        }
    }
}
