import Spec.Screens.Measurements

open Lean Detector

namespace Evidence.Screens

private def positiveDecimal (text : String) : Except String Nat := do
  let some value := text.toNat? | throw s!"expected a positive decimal, got {text}"
  require (value > 0 && toString value == text) s!"expected canonical positive decimal, got {text}"
  return value

private def splitAt (text delimiter : String) : Except String (String × String) :=
  match text.splitOn delimiter with
  | first :: second :: rest => pure (first, String.intercalate delimiter (second :: rest))
  | _ => throw s!"missing {repr delimiter}"

private def notificationForm (text : String) : Except String (String × String × String) := do
  let opening := "[cafleet #"
  let closing := "] resume your work if something was running | "
  let body ← orError (text.dropPrefix? opening) "invalid notification envelope"
  let (message, remainder) ← splitAt body.toString " from #"
  let (sender, tail) ← splitAt remainder closing
  let (tag, payload) ← splitAt tail ": "
  let _ ← positiveDecimal message
  let _ ← positiveDecimal sender
  require (!payload.isEmpty && !payload.contains '\n') "invalid notification payload"
  let envelope := s!"{opening}{message} from #{sender}] resume your work if something was running"
  return (envelope, tag, payload)

private def notificationPart (text : String) : Except String (Nat × Nat × String) := do
  let suffix :: previous := (text.splitOn " [").reverse
    | throw "missing part numbering"
  let payload := String.intercalate " [" previous.reverse
  require (suffix.endsWith "]" && !payload.isEmpty) "invalid part numbering"
  let [index, total] := (String.ofList (suffix.toList.take (suffix.length - 1))).splitOn "/"
    | throw "invalid part numbering"
  let i ← positiveDecimal index
  let n ← positiveDecimal total
  require (n ≥ 2 && i ≤ n) "part index exceeds series range"
  return (i, n, payload)

private structure Series where
  single : Bool := false
  hold : Bool := false
  geometry : Option (Nat × Nat) := none
  identity : Option (String × Nat) := none
  parts : List (Nat × String) := []

private def notificationBoundary (plan : Plan) : Nat :=
  match plan.framing, plan.limit with
  | .plain, some (.bytes n) | .plain, some (.scalars n) => min 512 n
  | _, _ => 512

private def checkNotification (backend : Backend) (capture : Captured) (claim : Notification)
    (series : Series) : Except String Series := do
  capture.checkMux claim.mux
  require (claim.role == .director || capture.recording.source.isSome)
    "member notification requires live cursor metadata"
  let size := (capture.recording.rows, capture.recording.cols)
  require (series.geometry.all (· == size)) "notification series viewport changed"
  let series := {series with geometry := some size}
  let plan := submissionPlan backend claim.role .prompt
  let boundary := notificationBoundary plan
  let visibleFit := fun text => notificationFitFor backend capture.screen claim.role text == some true
  if let some (.bytes _) := plan.limit then
    require (claim.literal.toList.all (fun scalar => scalar.toNat < 128))
      "byte-measured notification must use ASCII"
  let (envelope, tag, payload) ← notificationForm claim.literal
  let allowed := plan.framing == .bracketedPaste || withinLimit claim.literal plan.limit
  match claim.kind with
  | "single" =>
    require (!series.single && tag == "body" && allowed && claim.literal.length == boundary)
      "expected one single notification at the boundary"
    require ((← capture.kind claim.role) == Kind.text.name) "single notification requires a native draft"
    checkLiteral backend capture [claim.literal] true
    require (visibleFit claim.literal) "single notification exceeds composer fit"
    return {series with single := true}
  | "part" =>
    require (tag == "part" && allowed && claim.literal.length ≤ boundary)
      "part exceeds notification boundary or has the wrong tag"
    require ((← capture.kind claim.role) == Kind.text.name) "notification part requires a native draft"
    checkLiteral backend capture [claim.literal] true
    require (visibleFit claim.literal) "part exceeds composer fit"
    let (index, total, text) ← notificationPart payload
    let identity := (envelope, total)
    require (series.identity.all (· == identity) && !series.parts.any (·.1 == index))
      "inconsistent envelope, total or repeated part index"
    return {series with identity := some identity, parts := (index, text) :: series.parts}
  | "hold" =>
    require (!series.hold && tag == "body" && claim.literal.length == boundary + 1)
      "expected one held notification a scalar above the boundary"
    checkEmpty backend capture claim.role
    require ((← capture.kind claim.role) == "composer_empty") "hold requires verified empty composer"
    let first ← orError payload.toList.head? "missing first payload scalar"
    let smallest := s!"{envelope} | part: {first} [1/2]"
    let limitedFit := fun text =>
      (plan.framing == .bracketedPaste || withinLimit text plan.limit) && visibleFit text
    require (!limitedFit claim.literal && !limitedFit smallest) "held notification has a fitting insertion"
    return {series with hold := true}
  | kind => throw s!"unknown notification kind {kind}"

@[spec_entry] def checkNotificationCitations (backend : Backend) (role : Role)
    (captures : List Captured) : Except String Unit := do
  let mut tmux : Series := {}
  let mut herdr : Series := {}
  for capture in captures do
    let (updatedTmux, updatedHerdr) ← (do
      let claim ← orError capture.notification "missing notification_evidence"
      require (claim.role == role) "notification_evidence role differs from subject"
      match claim.mux with
      | .tmux => pure (← checkNotification backend capture claim tmux, herdr)
      | .herdr => pure (tmux, ← checkNotification backend capture claim herdr))
      |>.mapError (fun reason => s!"{capture.id}: {reason}")
    tmux := updatedTmux
    herdr := updatedHerdr
  for (mux, series) in [(Mux.tmux, tmux), (.herdr, herdr)] do
    let label := s!"{mux.name} notification boundary"
    require series.single s!"{label}: missing single"
    match series.identity with
    | none => require series.hold s!"{label}: missing hold or complete part series"
    | some (envelope, total) =>
      require (!series.hold && series.parts.length == total) s!"{label}: incomplete part series"
      let ordered := series.parts.mergeSort (fun first second => first.1 ≤ second.1)
      let text := envelope ++ " | body: " ++ String.join (ordered.map Prod.snd)
      let boundary := notificationBoundary (submissionPlan backend role .prompt)
      require (text.length == boundary + 1) s!"{label}: reconstructed literal has wrong length"

private structure MatrixCell where
  state : String
  kind : String
  mux : Mux
  rows : Nat
  cols : Nat
  primary : Bool

private def readCell (backend : Backend) (capture : Captured) : Except String (Option MatrixCell) := do
  let marker := "-composer-geometry-"
  unless (capture.id.splitOn marker).length > 1 do return none
  let (leading, tail) ← splitAt capture.id marker
  let version ← capture.version
  require (leading == s!"{backend.name}-{version}") "geometry ID backend or version differs"
  let [state, kind, mux, size, ordinal] := tail.splitOn "-" | throw "geometry ID has invalid shape"
  let [height, width] := size.splitOn "x" | throw "geometry ID must give rows and columns"
  let _ ← positiveDecimal ordinal
  let rows ← positiveDecimal height
  let cols ← positiveDecimal width
  let mux ← Mux.decode (toJson mux)
  require (["idle", "working"].contains state) "geometry ID must identify idle or working state"
  require (rows == capture.recording.rows && cols == capture.recording.cols)
    "geometry ID dimensions differ from recording"
  capture.checkMux mux
  let primary := capture.recording.source.any (fun (alternate, _, _) => !alternate) ||
    (capture.recording.source.isNone && backend == .opencode)
  let records := operationClaims capture .prompt mux
  if kind == "hold" then
    require (records.any (fun claim => claim.kind == "geometry_hold")) "missing geometry_hold claim"
  else
    let measurement ← orError (measured records) "missing geometry claim"
    let literal := retained records
    if kind == "empty" then
      require (geometryEmpty backend capture && measurement.shown == 1 && literal.isNone &&
        measurement.unreadable.isNone) "empty geometry cell has draft evidence"
    else
      let typed ← orError (literal.orElse (fun _ => measurement.unreadable.map Prod.snd))
        "missing geometry literal"
      let needed ← requiredAt backend capture typed
      let visible := (geometry backend).visibleRows rows false
      let extra := backend == .opencode && version == "2.3.2" &&
        ((mux == .tmux && [4, 5].contains rows && cols == 40) ||
         (mux == .herdr && [3, 4].contains rows && cols == 39))
      let boundary := visible + if extra then 1 else 0
      let filled := measurement.shown ≥ visible && (!extra || measurement.shown == boundary)
      let valid := match kind with
        | "one" => measurement.shown == 1 && needed == 1 && literal.isSome
        | "v0" => filled && measurement.shown > 1 && needed == boundary && literal.isSome
        | "partial" => filled && needed > boundary
        | _ => literal.isSome
      require valid s!"geometry {kind}: required={needed}, visible={visible}, shown={measurement.shown}"
  return some ⟨state, kind, mux, rows, cols, primary⟩

@[spec_entry] def checkGeometryMatrix (backend : Backend) (captures : List Captured) : Except String Unit := do
  let cells ← captures.filterMapM (fun capture =>
    (readCell backend capture).mapError (fun reason => s!"{capture.id}: {reason}"))
  let geometry := Detector.geometry backend
  let regular := [(9, 80), (9, 120), (12, 80), (12, 120)]
  for mux in [Mux.tmux, Mux.herdr] do
    let label := s!"composer geometry for {backend.name} requires measured fixtures on {mux.name}"
    let axis := cells.filter (·.mux == mux)
    let sizes := if mux == Mux.tmux then
      regular ++ [(geometry.minRows, geometry.minCols), (5, 40), (2, 10)]
    else regular ++ [(2, 10)]
    for (rows, cols) in sizes do
      for state in ["idle", "working"] do
        let indexes := axis.filter (fun cell => cell.state == state && cell.rows == rows &&
          (cell.cols == cols || (mux == Mux.herdr && cell.primary && cell.cols + 1 == cols)))
        let kinds := indexes.map MatrixCell.kind
        if kinds.contains "hold" then
          require (kinds == ["hold"]) s!"{label}: {state} {rows}x{cols} needs a single hold case"
        else
          require (["empty", "one", "partial"].all kinds.contains &&
            (geometry.visibleRows rows false ≤ 1 || kinds.contains "v0"))
            s!"{label}: {state} {rows}x{cols}"

end Evidence.Screens

attribute [guide_entry] Evidence.Screens.checkGeometryMatrix
  Evidence.Screens.checkNotificationCitations
