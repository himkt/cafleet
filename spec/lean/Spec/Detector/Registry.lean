import Spec.Guide

namespace Detector

inductive Backend where
  | claude | codex | opencode
  deriving BEq, DecidableEq, Repr

def Backend.all : List Backend := [.claude, .codex, .opencode]

def Backend.parse : String → Except String Backend
  | "claude" => .ok .claude
  | "codex" => .ok .codex
  | "opencode" => .ok .opencode
  | name => .error s!"unknown detector backend {name}"

def Backend.name : Backend → String
  | .claude => "claude"
  | .codex => "codex"
  | .opencode => "opencode"

inductive Kind where
  | permission | continuation | question | unknownInteraction | empty | text | unknown
  deriving BEq, DecidableEq, Repr

def Kind.name : Kind → String
  | .permission => "permission_request"
  | .continuation => "permission_continuation"
  | .question => "question"
  | .unknownInteraction => "unknown_interaction"
  | .empty => "composer_empty"
  | .text => "composer_text"
  | .unknown => "unknown"

structure Rule where
  id : String
  kind : Kind
  priority : Nat
  continues : Option String := none
  deriving Repr

private def interactionRules : Backend → List Rule
  | .claude =>
    ["auto-check-permission", "bash-permission", "auto-ask-permission",
      "bash-permission-auto-tip", "read-outside-permission", "bash-permission-no-tip",
      "read-file-permission", "edit-file-permission", "create-file-permission"].map
        (fun id => ⟨"claude-" ++ id, .permission, 100, none⟩) ++
    ["auto-check-notice", "auto-startup", "auto-env-setup-wizard", "auto-default-nudge",
      "question-pending-notice", "ask-user-question", "ask-user-question-review"].map
        (fun id => ⟨"claude-" ++ id, .question, 100, none⟩)
  | .codex => [⟨"codex-exec-approval", .permission, 100, none⟩]
  | .opencode =>
    [⟨"opencode-shell-permission", .permission, 100, none⟩,
     ⟨"opencode-shell-permission-compact", .permission, 100, none⟩,
     ⟨"opencode-reject-reason", .continuation, 100, some "opencode-shell-permission"⟩,
     ⟨"opencode-reject-reason-compact", .continuation, 100,
       some "opencode-shell-permission-compact"⟩]

def rules (backend : Backend) : List Rule :=
  interactionRules backend ++
    [⟨backend.name ++ "-idle-composer", .empty, 50, none⟩,
     ⟨backend.name ++ "-suggestion-composer", .empty, 50, none⟩,
     ⟨backend.name ++ "-composer-text", .text, 40, none⟩]

inductive Gate where
  | focus (choice : String)
  | continuation (rule : String)
  deriving BEq, Repr

structure Stage where
  bytes : List UInt8
  gate : Option Gate := none
  deriving Repr

structure AnswerPlan where
  id : String
  request : String
  choice : String
  stages : List Stage
  persistent : Bool := false
  deriving Repr

private def key (byte : Char) (gate : Option Gate := none) : Stage :=
  ⟨[byte.toNat.toUInt8], gate⟩

private def allowDeny (request allow deny : String) (yes no : List Stage) : List AnswerPlan :=
  [⟨allow, request, "allow-once", yes, false⟩, ⟨deny, request, "deny-once", no, false⟩]

private def claudeDigits (request id : String) (yes no : Char) : List AnswerPlan :=
  allowDeny ("claude-" ++ request) s!"claude-{id}-allow-digit" s!"claude-{id}-deny-digit"
    [key yes] [key no]

private def opencodeAnswers (suffix : String) : List AnswerPlan :=
  let answerSuffix := if suffix.isEmpty then "" else "-compact"
  allowDeny ("opencode-shell-permission" ++ suffix)
    ("opencode-shell" ++ answerSuffix ++ "-allow-once")
    ("opencode-shell" ++ answerSuffix ++ "-deny-once")
    [key '\r' (some (.focus "allow-once"))]
    [key 'h' (some (.focus "allow-once")), key '\r' (some (.focus "deny-once")),
     key '\r' (some (.continuation ("opencode-reject-reason" ++ suffix)))]

def answerPlans : Backend → List AnswerPlan
  | .claude =>
    allowDeny "claude-auto-check-permission" "claude-auto-check-allow" "claude-auto-check-deny"
      [⟨[14], some (.focus "deny-once")⟩, key '\r' (some (.focus "allow-once"))]
      [key '\r' (some (.focus "deny-once"))] ++
    claudeDigits "bash-permission" "bash" '1' '4' ++
    claudeDigits "auto-ask-permission" "auto-ask" '1' '2' ++
    claudeDigits "bash-permission-auto-tip" "bash-auto-tip" '1' '4' ++
    claudeDigits "read-outside-permission" "read-outside" '4' '3' ++
    claudeDigits "read-file-permission" "read-file" '1' '3' ++
    claudeDigits "edit-file-permission" "edit-file" '1' '3' ++
    claudeDigits "create-file-permission" "create-file" '1' '3' ++
    claudeDigits "bash-permission-no-tip" "bash-no-tip" '1' '3' ++
    [⟨"claude-auto-default-decline", "claude-auto-default-nudge", "decline",
       [⟨[14], some (.focus "accept")⟩, key '\r' (some (.focus "decline"))], true⟩,
     ⟨"claude-auto-env-setup-not-now-digit", "claude-auto-startup", "not-now", [key '2'], true⟩,
     ⟨"claude-auto-env-setup-dont-show-again-digit", "claude-auto-startup", "dont-show-again",
       [key '3'], true⟩]
  | .codex => allowDeny "codex-exec-approval" "codex-exec-allow-y" "codex-exec-deny-digit"
    [key 'y'] [key '3']
  | .opencode => opencodeAnswers "" ++ opencodeAnswers "-compact"

def citationSubjects (backend : Backend) : List String :=
  ["detection", "composer", "director_pty", "submission/prompt", "submission/exec",
    "notification/member", "notification/director"] ++
    (answerPlans backend).map (fun plan => "answer/" ++ plan.id) ++
    ((rules backend).filter (fun rule => rule.kind == .continuation)).map
      (fun rule => "rule/" ++ rule.id)

def admissibleCitation (backend : Backend) (subject : String) : Bool :=
  (citationSubjects backend).contains subject || (rules backend).any ("rule/" ++ ·.id == subject)

def validChoiceId (id : String) : Bool :=
  1 ≤ id.utf8ByteSize && id.utf8ByteSize ≤ 64 &&
    (id.splitOn "-").all (fun part => !part.isEmpty && part.toList.all
      (fun ch => ('a' ≤ ch && ch ≤ 'z') || ('0' ≤ ch && ch ≤ '9')))

def validAnswerPlan (plan : AnswerPlan) : Bool :=
  validChoiceId plan.choice && !plan.stages.isEmpty && plan.stages.length ≤ 16 &&
    (plan.stages.map (·.bytes.length)).sum ≤ 4096 &&
    plan.stages.all (fun stage => !stage.bytes.isEmpty && stage.bytes.length ≤ 256 &&
      !stage.bytes.contains 27) &&
    (plan.stages.all (·.gate.isNone) || (plan.stages.all (·.gate.isSome) &&
      plan.stages.getLast?.any (fun stage => match stage.gate with
        | some (.focus choice) => choice == plan.choice
        | some (.continuation _) => true
        | none => false)))

inductive Operation where
  | prompt | exec
  deriving BEq, DecidableEq, Repr

inductive Role where
  | member | director
  deriving BEq, DecidableEq, Repr

inductive Framing where
  | plain | bracketedPaste
  deriving BEq, DecidableEq, Repr

inductive Limit where
  | scalars (count : Nat)
  | bytes (count : Nat)
  deriving BEq, DecidableEq, Repr

structure Plan where
  operationPrefix : String
  framing : Framing
  limit : Option Limit
  submit : List UInt8
  deriving Repr

def submissionPlan (backend : Backend) (role : Role) (operation : Operation) : Plan :=
  let operationPrefix := if operation == .exec then "! " else ""
  let (framing, limit) := match backend with
    | .claude => (Framing.plain, some (Limit.scalars 456))
    | .opencode => (.plain, some (.scalars 380))
    | .codex => (.bracketedPaste, if role == .director then none else
        some (.bytes (if operation == .exec then 1000 else 1024)))
  ⟨operationPrefix, framing, limit, [13]⟩

structure Geometry where
  minRows : Nat
  minCols : Nat
  margin : Nat
  window : Nat → Nat
  reserved : Nat → Nat
  headroom : Nat

def geometry : Backend → Geometry
  | .claude => ⟨9, 80, 4, fun rows => max 3 (rows / 2 - 5),
      fun rows => if rows < 9 then rows else if rows < 12 then 8 else 4, 4⟩
  | .codex => ⟨5, 40, 3, fun rows =>
      if rows < 5 then 0 else if rows < 8 then rows - 2 else if rows < 14 then 6 else
      if rows == 14 then 7 else if rows < 18 then 8 else if rows < 21 then 10 else rows,
      fun _ => 2, 2⟩
  | .opencode => ⟨4, 40, 4, fun _ => 6, fun _ => 3, 0⟩

def Geometry.textColumns (geometry : Geometry) (cols : Nat) : Nat := cols - geometry.margin

def Geometry.visibleRows (geometry : Geometry) (rows : Nat) (explicit : Bool) : Nat :=
  min (geometry.window rows) (rows - geometry.reserved rows - if explicit then geometry.headroom else 0)

def literalSettleMs : Backend → Nat
  | .codex => 1000
  | _ => 500

def minimumAttemptMs (backend : Backend) (hasPlan verified : Bool) : Nat :=
  literalSettleMs backend + (if hasPlan then 0 else 500) + (if verified then 2000 else 0) + 250

attribute [spec_entry] Backend.all Backend.parse rules answerPlans citationSubjects admissibleCitation
  validChoiceId validAnswerPlan submissionPlan geometry Geometry.textColumns Geometry.visibleRows
  literalSettleMs minimumAttemptMs

end Detector

attribute [guide_entry] Detector.Backend.all Detector.Backend.parse Detector.rules Detector.geometry
  Detector.Geometry.textColumns Detector.Geometry.visibleRows Detector.citationSubjects
  Detector.admissibleCitation Detector.answerPlans Detector.validChoiceId
