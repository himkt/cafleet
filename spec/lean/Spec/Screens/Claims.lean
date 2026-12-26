import Spec.Screens.Raw
import Spec.Detector.Registry

open Lean Detector

namespace Evidence.Screens

def require (condition : Bool) (reason : String) : Except String Unit :=
  unless condition do throw reason

inductive Mux where
  | tmux | herdr
  deriving BEq, DecidableEq, Repr

def Mux.name : Mux → String
  | .tmux => "tmux"
  | .herdr => "herdr"

def Mux.decode (value : Json) : Except String Mux := do
  match ← value.getStr? with
  | "tmux" => pure .tmux
  | "herdr" => pure .herdr
  | mux => throw s!"unknown multiplexer {mux}"

def operationName : Operation → String
  | .prompt => "prompt"
  | .exec => "exec"

private def decodeOperation (value : Json) : Except String Operation := do
  match ← value.getStr? with
  | "prompt" => pure .prompt
  | "exec" => pure .exec
  | operation => throw s!"unknown operation {operation}"

private def decodeFraming (value : Json) : Except String Framing := do
  match ← value.getStr? with
  | "plain" => pure .plain
  | "bracketed_paste" => pure .bracketedPaste
  | name => throw s!"unknown literal_framing {name}"

private def decodeLimit (value : Json) : Except String Limit := do
  closed value ["unit", "max"]
  let max ← atField value "max" Json.getNat?
  require (max > 0) "plain_literal_limit.max: expected positive limit"
  match ← atField value "unit" Json.getStr? with
  | "scalars" => pure (.scalars max)
  | "bytes" => pure (.bytes max)
  | unit => throw s!"unknown literal limit unit {unit}"

def withinLimit (literal : String) : Option Limit → Bool
  | none => true
  | some (.scalars max) => literal.length ≤ max
  | some (.bytes max) => literal.utf8ByteSize ≤ max

private def literal (value : Json) : Except String String :=
  match value with
  | .str text => pure text
  | _ => do
    closed value ["repeat", "count", "prefix"]
    let unit ← atField value "repeat" nonblank
    let count ← atField value "count" (within 1 18446744073709551615)
    let mut text ← atField value "prefix" Json.getStr?
    for _ in [:count] do
      text := text ++ unit
    return text

structure GeometryClaim where
  columns : Nat
  visible : Nat
  shown : Nat
  unreadable : Option (String × String)

inductive Claim where
  | framing (value : Framing)
  | plainLimit (value : Option Limit)
  | postSubmit
  | unsubmitted (literal : String)
  | geometry (value : GeometryClaim)
  | hold (eligibility : String)

def Claim.kind : Claim → String
  | .framing _ => "framing"
  | .plainLimit _ => "plain_limit"
  | .postSubmit => "post_submit"
  | .unsubmitted _ => "unsubmitted_literal"
  | .geometry _ => "geometry"
  | .hold _ => "geometry_hold"

structure ClaimRecord where
  operation : Operation
  mux : Mux
  claim : Claim

private def decodeGeometry (value : Json) : Except String GeometryClaim := do
  let columns ← atField value "text_columns" Json.getNat?
  let visible ← atField value "visible_text_rows" Json.getNat?
  let shown ← atField value "text_rows" Json.getNat?
  let rule ← optionalField value "rule_id" nonblank
  let typed ← optionalField value "typed_literal" literal
  match rule, typed with
  | some id, some text => pure ⟨columns, visible, shown, some (id, text)⟩
  | none, none => pure ⟨columns, visible, shown, none⟩
  | _, _ => throw "geometry: rule_id and typed_literal must appear together"

private def decodeClaim (value : Json) : Except String ClaimRecord := do
  let operation ← atField value "operation" decodeOperation
  let mux ← atField value "multiplexer" Mux.decode
  let kind ← atField value "kind" Json.getStr?
  let common := ["operation", "multiplexer", "kind"]
  let claim ← match kind with
    | "framing" => do
      closed value (common ++ ["literal_framing"])
      Claim.framing <$> atField value "literal_framing" decodeFraming
    | "plain_limit" => do
      closed value (common ++ ["plain_literal_limit"])
      Claim.plainLimit <$> atField value "plain_literal_limit" (nullable decodeLimit)
    | "post_submit" => do
      closed value common
      pure Claim.postSubmit
    | "unsubmitted_literal" => do
      closed value (common ++ ["expected_literal"])
      Claim.unsubmitted <$> atField value "expected_literal" literal
    | "geometry" => do
      closed value (common ++ ["text_columns", "visible_text_rows", "text_rows"])
        ["rule_id", "typed_literal"]
      Claim.geometry <$> decodeGeometry value
    | "geometry_hold" => do
      closed value (common ++ ["expected_eligibility"])
      Claim.hold <$> atField value "expected_eligibility" (allowed ["hold:geometry", "composer_empty"])
    | other => throw s!"unknown composer evidence kind {other}"
  return ⟨operation, mux, claim⟩

@[spec_entry] def decodeClaims (value : Json) : Except String (List ClaimRecord) := do
  let fields ← optionalField value "composer_evidence" Json.getArr?
  match fields with
  | none => pure []
  | some fields =>
    require (!fields.isEmpty) "composer_evidence: expected a nonempty array"
    let claims ← fields.toList.mapM decodeClaim
    let kind := fun (record : ClaimRecord) => record.claim.kind
    require (distinct (claims.map (fun record => (record.operation, record.mux, kind record))))
      "composer_evidence: duplicate operation, multiplexer and kind"
    let retained := claims.any (fun record => kind record == "unsubmitted_literal")
    if claims.any (fun record => kind record == "geometry_hold") then
      require (!retained && !claims.any (fun record => kind record == "geometry"))
        "composer_evidence: geometry_hold conflicts with geometry or unsubmitted_literal"
    for record in claims do
      if let .geometry measured := record.claim then
        require (!measured.unreadable.isSome || !retained)
          "composer_evidence: unreadable geometry conflicts with unsubmitted_literal"
    return claims

structure Notification where
  role : Role
  mux : Mux
  kind : String
  literal : String

private def decodeNotification (value : Json) : Except String Notification := do
  closed value ["role", "multiplexer", "kind", "literal"]
  let role ← atField value "role" (allowed ["member", "director"])
  let mux ← atField value "multiplexer" Mux.decode
  let kind ← atField value "kind" (allowed ["single", "part", "hold"])
  let text ← atField value "literal" nonblank
  return ⟨if role == "member" then .member else .director, mux, kind, text⟩

@[spec_entry] def decodeNotificationClaim (value : Json) : Except String (Option Notification) :=
  optionalField value "notification_evidence" decodeNotification

end Evidence.Screens

attribute [guide_entry] Evidence.Screens.decodeClaims Evidence.Screens.decodeNotificationClaim
