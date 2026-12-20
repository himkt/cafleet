use crate::config::{Settings, default_database_url};
use crate::runtime::preview::{MessageDelivery, MessageDeliveryState};
use serde::Serialize;
use serde_json::Value;

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Source {
    Live,
    Sampled,
}

impl Source {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Sampled => "sampled",
        }
    }
}

#[derive(Serialize)]
pub(super) struct Delivery {
    state: MessageDeliveryState,
    message_id: i64,
    source: Source,
    recovery: String,
}

impl Delivery {
    pub(super) fn new(
        message: MessageDelivery,
        source: Source,
        settings: &Settings,
        database_identity: &Value,
    ) -> Self {
        let mut lookup = format!("cafleet message show {} --json", message.message_id);
        if settings.database_url_explicit && !selects_default_database(database_identity) {
            lookup.push_str(&format!(
                " --database-url {}",
                super::shell_word(&settings.database_url)
            ));
        }
        let recovery = match message.state {
            MessageDeliveryState::AccountingPending => format!(
                "Restore write access to the original database and rerun this check. The same PTY owner retries recording automatically. Inspect {lookup} and the pane before submitting the draft or arranging a resend."
            ),
            MessageDeliveryState::Fenced => format!(
                "Inspect {lookup} and the pane or transcript. End or recover the affected runner or Director session through CAFleet to retire its reservation, then check later queued messages before arranging a resend."
            ),
        };
        Self {
            state: message.state,
            message_id: message.message_id,
            source,
            recovery,
        }
    }

    pub(super) fn detail(&self, key: &str) -> String {
        format!(
            "{key}={} message={} source={}. {}",
            self.state.as_str(),
            self.message_id,
            self.source.as_str(),
            self.recovery,
        )
    }
}

fn selects_default_database(database_identity: &Value) -> bool {
    let Ok(default) = default_database_url() else {
        return false;
    };
    let canonical = database_identity["canonical_path"]
        .as_str()
        .expect("validated database identity has a canonical path");
    crate::config::non_default_database_url(canonical, &default)
        .expect("generated default database URL is valid")
        .is_none()
}
