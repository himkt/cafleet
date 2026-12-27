use super::detector::NativeEditor;
use super::geometry::ComposerGeometry;
use super::native_match::NativeMatch;
use super::terminal::{AnswerPlan, ComposerOperation, ComposerPlan, DirectorPty};
use super::{CodingAgent, claude, codex, opencode};
use crate::error::Result;
use crate::runtime::ScreenSnapshot;

impl CodingAgent {
    pub(crate) fn composer_minimum(self) -> (u16, u16) {
        let geometry = self.native_composer_geometry();
        (geometry.min_rows, geometry.min_columns)
    }

    pub(crate) fn composer_plan(self, operation: ComposerOperation) -> ComposerPlan {
        match self {
            Self::Claude => claude::composer_plan(operation),
            Self::Codex => codex::composer_plan(operation),
            Self::Opencode => opencode::composer_plan(operation),
        }
    }

    pub(crate) fn director_minimum_version(self) -> &'static semver::Version {
        &self.native_director_pty().minimum_version
    }

    pub(crate) fn director_pty(self, version: &str) -> Option<&'static DirectorPty> {
        let pty = self.native_director_pty();
        let version = super::NativeVersion::parse(version)?;
        version
            .0
            .cmp_precedence(&pty.minimum_version)
            .is_ge()
            .then_some(pty)
    }

    pub(super) fn native_director_pty(self) -> &'static DirectorPty {
        match self {
            Self::Claude => claude::director_pty(),
            Self::Codex => codex::director_pty(),
            Self::Opencode => opencode::director_pty(),
        }
    }

    fn native_composer_geometry(self) -> ComposerGeometry {
        match self {
            Self::Claude => claude::composer_geometry(),
            Self::Codex => codex::composer_geometry(),
            Self::Opencode => opencode::composer_geometry(),
        }
    }

    pub(super) fn native_editor(self) -> &'static NativeEditor {
        match self {
            Self::Claude => claude::editor(),
            Self::Codex => codex::editor(),
            Self::Opencode => opencode::editor(),
        }
    }

    pub(super) fn native_empty_matches(self, screen: &ScreenSnapshot) -> Result<Vec<NativeMatch>> {
        self.native_editor().empty_matches(screen)
    }

    #[cfg(test)]
    pub(super) fn native_draft_match(self, screen: &ScreenSnapshot) -> Result<Option<NativeMatch>> {
        match self {
            Self::Claude => claude::draft_match(screen),
            Self::Codex => codex::draft_match(screen),
            Self::Opencode => opencode::draft_match(screen),
        }
    }

    pub(super) fn native_interactions(self, screen: &ScreenSnapshot) -> Result<Vec<NativeMatch>> {
        match self {
            Self::Claude => claude::interactions(screen),
            Self::Codex => codex::interactions(screen),
            Self::Opencode => opencode::interactions(screen),
        }
    }

    pub(crate) fn answer_requests(self) -> &'static [&'static str] {
        match self {
            Self::Claude => claude::ANSWER_REQUESTS,
            Self::Codex => codex::ANSWER_REQUESTS,
            Self::Opencode => opencode::ANSWER_REQUESTS,
        }
    }

    pub(super) fn native_answer_plans(self, request: &str) -> Vec<AnswerPlan> {
        if !self.answer_requests().contains(&request) {
            return Vec::new();
        }
        match self {
            Self::Claude => claude::plans_for_request(request),
            Self::Codex => codex::plans_for_request(request),
            Self::Opencode => opencode::plans_for_request(request),
        }
    }

    #[cfg(test)]
    pub(crate) fn conformance_answer_plans(self) -> Vec<AnswerPlan> {
        self.answer_requests()
            .iter()
            .flat_map(|id| self.native_answer_plans(id))
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn conformance_continuation_rules(self) -> &'static [&'static str] {
        match self {
            Self::Claude | Self::Codex => &[],
            Self::Opencode => opencode::CONTINUATION_RULES,
        }
    }
}
