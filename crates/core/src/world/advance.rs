//! The clock-advance scheduler (spec §6.2, §7).
//!
//! Advancing walks virtual time forward in event order toward a target:
//! repeatedly find the earliest scheduled subscription renewal/cancellation at
//! or before the target, move the clock *to that moment*, and fire the
//! corresponding cascade trigger — so every cascade runs at exactly the
//! virtual time it is due, in deterministic order (time, then subscription
//! id). When no cascade fixtures are loaded the walk degrades to simply
//! moving the clock (the pre-WS-E behavior).

use serde::Serialize;
use serde_json::{Value, json};

use crate::bus::Notification;
use crate::error::{CoreError, Result};
use crate::event::RequestCtx;
use crate::store::save_world_row;
use crate::world::World;

/// The outcome of an advance: the new time and the ids of events emitted by
/// cascades fired while walking there.
#[derive(Debug, Clone, Serialize)]
pub struct AdvanceReport {
    /// The virtual time after advancing.
    pub now: i64,
    /// Ids of events emitted during the walk, in emission order.
    pub events_emitted: Vec<String>,
}

/// One pending lifecycle moment: subscription `sub_id` is due for `trigger`
/// at virtual time `at`.
struct Due {
    at: i64,
    sub_id: String,
    trigger: &'static str,
    subscription: Value,
}

/// The next scheduled moment on the walk toward a target, of either kind.
enum Pending {
    /// A subscription renewal/cancellation, dispatched through its cascade.
    Lifecycle(Due),
    /// A checkout session reaching `expires_at`, expired directly (spec §10:
    /// `checkout.session.expired` is not a legal cascade trigger).
    SessionExpiry {
        /// Virtual time the session is due to expire.
        at: i64,
        /// The session id.
        session_id: String,
    },
}

impl Pending {
    /// The virtual time this moment is due.
    fn at(&self) -> i64 {
        match self {
            Self::Lifecycle(due) => due.at,
            Self::SessionExpiry { at, .. } => *at,
        }
    }
}

impl World {
    /// Advance the virtual clock to `target` (a no-op if `target` is in the
    /// past or present), firing every scheduled subscription renewal/cancel
    /// cascade and expiring every checkout session due on the way, each at the
    /// exact virtual time it comes due. Returns the events emitted while
    /// walking there, in emission order.
    pub fn advance_to(&mut self, target: i64) -> Result<AdvanceReport> {
        let mut events_emitted = Vec::new();

        while let Some(pending) = self.next_pending(target)? {
            if pending.at() > self.now() {
                self.set_clock(pending.at())?;
            }
            match pending {
                Pending::Lifecycle(due) => {
                    let (at, sub_id, trigger) = (due.at, due.sub_id.clone(), due.trigger);
                    let ctx = self.lifecycle_context(due.trigger, due.subscription)?;
                    // Scheduler-fired events carry no originating request (§8).
                    match self.run_trigger(trigger, ctx, &RequestCtx::default())? {
                        Some(outcome) => {
                            events_emitted.extend(outcome.events.into_iter().map(|e| e.id));
                        }
                        // The due trigger has no fixture packaged — stop
                        // scheduling rather than spin; the clock still reaches
                        // the target below.
                        None => break,
                    }
                    // Non-progress guard: a cascade that neither advances the
                    // period nor changes status would fire forever — fail loudly.
                    if let Some(Pending::Lifecycle(next)) = self.next_pending(target)?
                        && next.at == at
                        && next.sub_id == sub_id
                        && next.trigger == trigger
                    {
                        return Err(CoreError::Cascade(format!(
                            "cascade for '{trigger}' did not advance the schedule of \
                             {sub_id} (still due at {at})"
                        )));
                    }
                }
                Pending::SessionExpiry { session_id, .. } => {
                    let event = self.expire_session(&session_id)?;
                    events_emitted.push(event.id);
                }
            }
        }

        if target > self.now() {
            self.set_clock(target)?;
        }

        Ok(AdvanceReport {
            now: self.now(),
            events_emitted,
        })
    }

    /// The earliest pending moment at or before `target` — a subscription
    /// lifecycle cascade or a session expiry, whichever is sooner. Lifecycle
    /// moments win ties so renewals settle before same-instant expiries, for a
    /// deterministic walk. Lifecycle scanning is skipped entirely when no
    /// renewal/cancel fixtures are loaded (the pre-WS-E behaviour); session
    /// expiry needs no fixtures and always runs.
    fn next_pending(&self, target: i64) -> Result<Option<Pending>> {
        let library = self.cascade_library();
        let lifecycle = if library.has_trigger("subscription.renew")
            || library.has_trigger("subscription.cancel")
        {
            self.next_scheduled(target)?.map(Pending::Lifecycle)
        } else {
            None
        };
        let expiry = self.next_session_expiry(target)?;

        Ok(match (lifecycle, expiry) {
            (Some(l), Some(e)) if e.at() < l.at() => Some(e),
            (Some(l), _) => Some(l),
            (None, e) => e,
        })
    }

    /// The earliest open checkout session whose `expires_at` is at or before
    /// `target` (ties broken by session id, for determinism). Scans sessions in
    /// Rust — local worlds hold a handful, not millions.
    fn next_session_expiry(&self, target: i64) -> Result<Option<Pending>> {
        let mut best: Option<(i64, String)> = None;
        for session in self.list_objects("checkout.session")? {
            if session.get("status").and_then(Value::as_str) != Some("open") {
                continue;
            }
            let Some(at) = session.get("expires_at").and_then(Value::as_i64) else {
                continue;
            };
            if at > target {
                continue;
            }
            let id = session
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if best
                .as_ref()
                .is_none_or(|(bat, bid)| (at, &id) < (*bat, bid))
            {
                best = Some((at, id));
            }
        }
        Ok(best.map(|(at, session_id)| Pending::SessionExpiry { at, session_id }))
    }

    /// Expire one open checkout session: set `status: "expired"` and emit the
    /// `checkout.session.expired` event (spec §10). Direct, not a cascade —
    /// expiry is not a legal cascade trigger. Returns the emitted event.
    fn expire_session(&mut self, id: &str) -> Result<crate::event::StripeEvent> {
        let updated = self.update_object(id, |session| {
            session["status"] = json!("expired");
        })?;
        self.emit_event(
            "checkout.session.expired",
            updated,
            None,
            &RequestCtx::default(),
        )
    }

    /// Build the trigger context for a scheduled lifecycle moment. Renewals
    /// resolve the default payment method's card outcome (spec §9: one
    /// `card_outcome` for checkout, scheduler, and `when` clauses) — from the
    /// stored `last4`, since PANs are never persisted (spec §15) — and carry
    /// the payment method so fixtures can reference it.
    fn lifecycle_context(&self, trigger: &str, subscription: Value) -> Result<Value> {
        let mut ctx = json!({ "subscription": subscription });
        if trigger == "subscription.renew" {
            let pm = ctx["subscription"]
                .get("default_payment_method")
                .and_then(Value::as_str)
                .and_then(|id| self.get_live_object(id).ok().flatten());
            let last4 = pm
                .as_ref()
                .and_then(|p| p.pointer("/card/last4"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let outcome =
                crate::cards::outcome_from_last4(last4, crate::cards::ChargeContext::OffSession);
            ctx["card"] = outcome.to_context();
            if let Some(pm) = pm {
                ctx["payment_method"] = pm;
            }
        }
        Ok(ctx)
    }

    /// The earliest scheduled renewal/cancellation at or before `target`
    /// (ties broken by subscription id, for determinism). Scans subscriptions
    /// in Rust — local worlds hold tens of subscriptions, not millions.
    fn next_scheduled(&self, target: i64) -> Result<Option<Due>> {
        let mut best: Option<Due> = None;

        for subscription in self.list_objects("subscription")? {
            let status = subscription
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("");
            if matches!(status, "canceled" | "incomplete_expired") {
                continue;
            }
            let Some(period_end) = subscription
                .pointer("/items/data")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|item| item.get("current_period_end").and_then(Value::as_i64))
                .min()
            else {
                continue;
            };

            let cancel_at = subscription.get("cancel_at").and_then(Value::as_i64);
            let cancel_at_period_end = subscription
                .get("cancel_at_period_end")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let (at, trigger) = match cancel_at {
                Some(c) if c <= period_end => (c, "subscription.cancel"),
                _ if cancel_at_period_end => (period_end, "subscription.cancel"),
                _ => (period_end, "subscription.renew"),
            };
            if at > target {
                continue;
            }

            let sub_id = subscription
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let earlier = best
                .as_ref()
                .is_none_or(|b| (at, &sub_id) < (b.at, &b.sub_id));
            if earlier {
                best = Some(Due {
                    at,
                    sub_id,
                    trigger,
                    subscription,
                });
            }
        }
        Ok(best)
    }

    /// Move the clock to `t` and persist clock + RNG state transactionally.
    fn set_clock(&mut self, t: i64) -> Result<()> {
        self.clock.set(t);
        let row = self.world_row()?;
        self.store.transaction(|tx| save_world_row(tx, &row))?;
        self.bus
            .publish(Notification::ClockAdvanced(json!({ "now": t })));
        Ok(())
    }
}
