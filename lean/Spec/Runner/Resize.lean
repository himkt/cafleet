import Spec.Runner

namespace Runner

@[spec_entry] theorem ingest_resize_duplicate (state : State) (turn : Turn) :
    ingest state { turn with resize := some state.ptySize } =
      ingest state { turn with resize := none } := by
  simp [ingest, observedResize]

@[spec_entry] theorem terminalResize_advances {before after : Terminal.State} {rows cols : Nat}
    (applied : Terminal.resize before rows cols = .ok after) :
    (Terminal.snapshot after).screenSeq = (Terminal.snapshot before).screenSeq + 1 := by
  unfold Terminal.resize at applied
  split at applied
  · contradiction
  · dsimp only at applied
    repeat' split at applied
    all_goals cases applied <;> rfl

@[spec_entry] theorem ingest_resize_boundary {state : State} {turn : Turn} {size : Nat × Nat}
    {terminal : Terminal.State} (reported : turn.resize = some size) (changed : size ≠ state.ptySize)
    (applied : Terminal.resize state.terminal size.1 size.2 = .ok terminal) (noOutput : turn.ptyReads = []) :
    let after := (ingest state turn).1
    after.terminal = terminal ∧ after.ptySize = size ∧
      after.resizeSeq = (Terminal.snapshot terminal).screenSeq ∧
      after.childOutputWatermark = state.childOutputWatermark ∧ after.drainProof = none := by
  have resize : observedResize state turn.resize = .ok (some (terminal, size)) := by
    simp [observedResize, reported, changed, applied] <;> rfl
  simp [ingest, resize, noOutput, Except.toOption, Option.join]

@[spec_entry] theorem resizeOutputCurrent_waits {state : State} (changed : 0 < state.resizeSeq)
    (stale : state.childOutputWatermark ≤ state.resizeSeq) : resizeOutputCurrent state = false := by
  simp [resizeOutputCurrent, Nat.ne_of_gt changed, Nat.not_lt.mpr stale]

@[spec_entry] theorem resizeOutputCurrent_after_child {state : State}
    (fresh : state.resizeSeq < state.childOutputWatermark) : resizeOutputCurrent state = true := by
  simp [resizeOutputCurrent, fresh]

@[spec_entry] theorem inspectEditor_resize_stale {state : State}
    (stale : resizeOutputCurrent state = false) : (inspectEditor state).verifiedChat = false := by
  simp [inspectEditor, notificationOutputCurrent, Editor.Inspection.withCurrentOutput,
    Editor.Inspection.verifiedChat, stale]

end Runner

attribute [guide_entry] Runner.resizeOutputCurrent_after_child
