//! Account allowance data reported by a live agent over ACP `quota/status`.
//! These are not context-window tokens, local spend, or calculated estimates.

use serde::Deserialize;
use serde_json::Value;
use std::collections::HashSet;

/// Latest full snapshot. Empty `pools` means no data, not zero consumption.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct AccountQuotaSnapshot {
    pub pools: Vec<AccountQuotaPool>,
}

/// One independently limited plan, credit balance, or set of models.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountQuotaPool {
    pub pool_id: String,
    pub label: Option<String>,
    pub state: Option<String>,
    pub meters: Vec<AccountQuotaMeter>,
}

/// Optional measurements stay unknown when omitted. Percentages may exceed 100.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountQuotaMeter {
    pub meter_id: String,
    pub label: Option<String>,
    pub used_percent: Option<f64>,
    pub used: Option<f64>,
    pub remaining: Option<f64>,
    pub limit: Option<f64>,
    pub unit: Option<String>,
    pub window: Option<String>,
    pub resets_at: Option<String>,
    pub status: Option<String>,
}

/// UI-safe statuses. Never expose raw errors, arbitrary metadata or URLs from an agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AccountQuotaError {
    #[error("the agent does not advertise account quota")]
    Unsupported,
    #[error("account quota requires sign-in")]
    SignInRequired,
    #[error("the agent did not report valid quota data")]
    Unavailable,
    #[error("the quota request timed out")]
    TimedOut,
    #[error("the account or connection changed")]
    Disconnected,
    #[error("another quota request is already in progress")]
    Busy,
}

impl AccountQuotaSnapshot {
    pub(crate) fn parse(value: &Value) -> Result<Self, AccountQuotaError> {
        let result: Self =
            serde::Deserialize::deserialize(value).map_err(|_| AccountQuotaError::Unavailable)?;
        let text_ok = |s: &str| !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control);
        let mut pools = HashSet::new();
        if result.pools.len() > 64
            || !result.pools.iter().all(|p| {
                let mut ids = HashSet::new();
                text_ok(&p.pool_id)
                    && pools.insert(&p.pool_id)
                    && p.label.as_deref().is_none_or(text_ok)
                    && p.state.as_deref().is_none_or(text_ok)
                    && p.meters.len() <= 64
                    && p.meters.iter().all(|m| {
                        text_ok(&m.meter_id)
                            && ids.insert(&m.meter_id)
                            && m.used_percent.is_none_or(|v| v >= 0.0)
                            && [&m.label, &m.unit, &m.window, &m.resets_at, &m.status]
                                .into_iter()
                                .all(|x| x.as_deref().is_none_or(text_ok))
                    })
            })
        {
            return Err(AccountQuotaError::Unavailable);
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn preserves_missing_amount_zero_and_overages_without_inventing_units() {
        let snap = AccountQuotaSnapshot::parse(&json!({"pools":[{"poolId":"plan","url":"https://example.invalid","meters":[{"meterId":"burst","usedPercent":115.3,"remaining":0}, {"meterId":"other"}]}]})).unwrap();
        let meters = &snap.pools[0].meters;
        assert_eq!(meters[0].used_percent, Some(115.3));
        assert_eq!(meters[0].remaining, Some(0.0));
        assert_eq!(meters[0].unit, None);
        assert_eq!(meters[1].used_percent, None);
        assert!(
            AccountQuotaSnapshot::parse(&json!({"pools":[]}))
                .unwrap()
                .pools
                .is_empty()
        );
    }
    #[test]
    fn rejects_ambiguous_or_malformed_snapshots() {
        for v in [
            json!({"used":8,"size":100}),
            json!({"pools":[{"poolId":"x"}]}),
            json!({"pools":[{"poolId":"x","meters":[]},{"poolId":"x","meters":[]}]}),
            json!({"pools":[{"poolId":"x","meters":[{"meterId":"a","usedPercent":-1}]}]}),
        ] {
            assert_eq!(
                AccountQuotaSnapshot::parse(&v),
                Err(AccountQuotaError::Unavailable)
            );
        }
    }
}
