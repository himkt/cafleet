use super::catalog::{AnswerPlan, ComposerOperation, ComposerPlan, DirectorPty};
use super::detector::NativeEditor;
use super::geometry::ComposerGeometry;
use super::native_match::NativeMatch;
use super::{CodingAgent, claude, codex, opencode};
use crate::broker::runtime::Coverage;
use crate::error::Result;
use crate::runtime::ScreenSnapshot;

impl CodingAgent {
    pub(crate) fn detection_coverage(self) -> Coverage {
        match self {
            Self::Claude | Self::Codex | Self::Opencode => Coverage::Tested,
        }
    }

    pub(crate) fn composer_minimum(self) -> Option<(u16, u16)> {
        let geometry = self.native_composer_geometry();
        Some((geometry.min_rows, geometry.min_columns))
    }

    pub(crate) fn composer_plan(self, operation: ComposerOperation) -> Option<ComposerPlan> {
        Some(match self {
            Self::Claude => claude::composer_plan(operation),
            Self::Codex => codex::composer_plan(operation),
            Self::Opencode => opencode::composer_plan(operation),
        })
    }

    pub(crate) fn director_pty(self, version: &str) -> Option<&'static DirectorPty> {
        let pty = self.native_director_pty();
        pty.supports_version(version).then_some(pty)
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

    #[cfg(test)]
    #[allow(
        dead_code,
        reason = "Release conformance uses this after the catalog switch"
    )]
    pub(super) fn native_geometry_for_rule(self, rule: &str) -> Option<&'static ComposerGeometry> {
        let editor = self.native_editor();
        (editor.text_rule == rule).then_some(&editor.geometry)
    }

    pub(super) fn native_editor(self) -> &'static NativeEditor {
        match self {
            Self::Claude => claude::editor(),
            Self::Codex => codex::editor(),
            Self::Opencode => opencode::editor(),
        }
    }

    pub(super) fn native_empty_matches(self, screen: &ScreenSnapshot) -> Result<Vec<NativeMatch>> {
        match self {
            Self::Claude => claude::empty_matches(screen),
            Self::Codex => codex::empty_matches(screen),
            Self::Opencode => opencode::empty_matches(screen),
        }
    }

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

    pub(super) fn native_answer_plans(self, request: &str) -> Vec<AnswerPlan> {
        match self {
            Self::Claude => claude::answer_plans(request),
            Self::Codex => codex::answer_plans(request),
            Self::Opencode => opencode::answer_plans(request),
        }
    }

    #[cfg(test)]
    #[allow(
        dead_code,
        reason = "Release conformance uses this after the catalog switch"
    )]
    pub(crate) fn conformance_answer_plans(self) -> Vec<AnswerPlan> {
        match self {
            Self::Claude => claude::all_answer_plans().collect(),
            Self::Codex => codex::all_answer_plans().collect(),
            Self::Opencode => opencode::all_answer_plans().collect(),
        }
    }

    #[cfg(test)]
    #[allow(
        dead_code,
        reason = "Release conformance uses this after the catalog switch"
    )]
    pub(crate) fn conformance_continuation_rules(self) -> &'static [&'static str] {
        match self {
            Self::Claude | Self::Codex => &[],
            Self::Opencode => opencode::CONTINUATION_RULES,
        }
    }
}
