//! Public pricing metadata for the models explicitly advertised by a plan.
//! Estimates are computed by the browser from the credited balance. This is
//! deliberately read-only: it neither creates an order nor touches the ledger.
use openproxy_db::pricing::{self, Price, PriceKind};
use openproxy_types::{Model, Result, combos::Combo};
use rusqlite::Connection;
use serde::Serialize;

fn is_zero_discount(v: &f64) -> bool {
    !v.is_finite() || *v <= 0.0
}

#[derive(Debug, Serialize)]
pub(super) struct ModelPricing {
    name: String,
    combo: bool,
    pricing_input_per_1m: Option<f64>,
    pricing_output_per_1m: Option<f64>,
    pricing_cached_per_1m: Option<f64>,
    #[serde(skip_serializing_if = "is_zero_discount")]
    pricing_discount_pct: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    official_pricing_input_per_1m: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    official_pricing_output_per_1m: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    official_pricing_cached_per_1m: Option<f64>,
    pricing_schedule: Option<serde_json::Value>,
}

/// One snapshot per request, not one catalog scan per badge or plan.
pub(super) struct PlanCatalog {
    combos: Vec<Combo>,
    models: Vec<Model>,
}

impl PlanCatalog {
    pub(super) fn load(conn: &Connection) -> Result<Self> {
        Ok(Self {
            combos: openproxy_db::combos::list_combos(conn)?,
            models: openproxy_db::models::list_active_all(conn)?,
        })
    }

    pub(super) fn prices(
        &self,
        conn: &Connection,
        models: &[String],
        combos: &[String],
    ) -> Result<Vec<ModelPricing>> {
        models
            .iter()
            .map(|name| self.entry(conn, name, false))
            .chain(
                combos.iter().map(|name| {
                    self.entry(conn, name.strip_prefix("combo:").unwrap_or(name), true)
                }),
            )
            .collect()
    }

    fn entry(&self, conn: &Connection, name: &str, combo: bool) -> Result<ModelPricing> {
        let bare = name.strip_prefix("combo:").unwrap_or(name);
        // Bare combo names are valid in allowed_models too. Display metadata
        // follows the public routing name rather than a guessed upstream rate.
        let matched_combo = self.combos.iter().find(|c| c.name == bare);
        let price = if let Some(c) = matched_combo {
            pricing::lookup_combo_price(conn, c.id.0)
        } else if combo || name.starts_with("combo:") {
            None
        } else {
            self.model_price(conn, name)
        }
        .filter(valid_token_price);
        let discount_pct = matched_combo.map_or(0.0, |c| c.pricing_discount_pct);
        let has_discount = discount_pct.is_finite() && discount_pct > 0.0;
        let effective = price.map(|p| {
            if has_discount {
                p.apply_discount(discount_pct)
            } else {
                p
            }
        });
        let schedule = matched_combo
            .and_then(|c| c.pricing_schedule.as_ref())
            .map(serde_json::to_value)
            .transpose()
            .map_err(|err| openproxy_types::CoreError::Internal(err.to_string()))?;
        Ok(ModelPricing {
            name: name.to_string(),
            combo,
            pricing_input_per_1m: effective.map(|p| p.input_per_1m),
            pricing_output_per_1m: effective.map(|p| p.output_per_1m),
            pricing_cached_per_1m: effective.and_then(|p| p.cached_per_1m),
            pricing_discount_pct: if has_discount { discount_pct } else { 0.0 },
            official_pricing_input_per_1m: if has_discount {
                price.map(|p| p.input_per_1m)
            } else {
                None
            },
            official_pricing_output_per_1m: if has_discount {
                price.map(|p| p.output_per_1m)
            } else {
                None
            },
            official_pricing_cached_per_1m: if has_discount {
                price.and_then(|p| p.cached_per_1m)
            } else {
                None
            },
            pricing_schedule: schedule,
        })
    }

    fn model_price(&self, conn: &Connection, name: &str) -> Option<Price> {
        // A wildcard or a provider-less name may match different priced
        // targets. Never advertise the cheapest one as a guaranteed rate.
        let mut prices = self.models.iter().filter_map(|m| {
            let full = format!("{}/{}", m.provider_id, m.model_id);
            (m.model_id.as_str() == name || full == name)
                .then(|| pricing::lookup_with_db(conn, m.provider_id.as_str(), m.model_id.as_str()))
        });
        let first = prices.next()??;
        for price in prices {
            let other = price?;
            if first.input_per_1m != other.input_per_1m
                || first.output_per_1m != other.output_per_1m
                || first.cached_per_1m != other.cached_per_1m
                || first.kind != other.kind
            {
                return None;
            }
        }
        Some(first)
    }
}

fn valid_token_price(p: &Price) -> bool {
    p.kind == PriceKind::Chat
        && [p.input_per_1m, p.output_per_1m]
            .into_iter()
            .chain(p.cached_per_1m)
            .all(|v| v.is_finite() && v >= 0.0)
}

#[cfg(test)]
#[path = "../../../tests/unit/handlers__credits_gateway__plan_catalog.rs"]
mod tests;
