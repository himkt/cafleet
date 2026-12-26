import Spec.Runner.WriteBoundary

namespace Runner.WriteBoundary

private def issueFor (state : State) (due : Due) : Effect → Option Issue
  | effect@(.request id (.ptyWrite write)) =>
    if notificationEffect effect then some ⟨state, due, id, write⟩ else none
  | _ => none

def enterIssuesFromEffects (state : State) (due : Due) (effects : List Effect) : List Issue :=
  effects.filterMap (issueFor state due)

@[spec_entry] def enterIssue (state : State) (turn : Turn) (due : Due) (editor : Editor.Inspection) :
    List Issue :=
  enterIssuesFromEffects state due (serviceEnter state turn due editor).2.1

@[spec_entry] theorem enterIssue_effects (state : State) (turn : Turn) (due : Due)
    (editor : Editor.Inspection) :
    (enterIssue state turn due editor).map Issue.effect =
      (serviceEnter state turn due editor).2.1.filter notificationEffect := by
  unfold enterIssue enterIssuesFromEffects
  induction (serviceEnter state turn due editor).2.1 with
  | nil => rfl
  | cons effect remaining ih =>
    cases effect <;> try simpa only [List.filterMap_cons, List.filter_cons, issueFor, notificationEffect,
      Bool.false_eq_true, ite_false] using ih
    case request id operation =>
      cases operation <;> try simpa only [List.filterMap_cons, List.filter_cons, issueFor, notificationEffect,
        Bool.false_eq_true, ite_false] using ih
      case ptyWrite write =>
        by_cases emitted : notificationEffect (.request id (.ptyWrite write)) = true
        · simp only [List.filterMap_cons, issueFor, emitted, ite_true, List.map_cons, Issue.effect,
            List.filter_cons, ih]
        · simp only [List.filterMap_cons, issueFor, emitted, Bool.false_eq_true, ite_false, List.filter_cons, ih]

@[spec_entry] theorem enterIssue_context (state : State) (turn : Turn) (due : Due) (editor : Editor.Inspection)
    (issue : Issue) (member : issue ∈ enterIssue state turn due editor) :
    issue.state = state ∧ issue.due = due := by
  obtain ⟨effect, original, found⟩ := List.mem_filterMap.mp member
  clear member original
  cases effect <;> try contradiction
  case request id operation =>
    cases operation <;> try contradiction
    case ptyWrite write =>
      by_cases emitted : notificationEffect (.request id (.ptyWrite write)) = true
      · simp [issueFor, emitted] at found
        cases found
        exact ⟨rfl, rfl⟩
      · simp [issueFor, emitted] at found

private theorem resolveEnter_checkpoints (state : State) (turn : Turn) (id : RequestId)
    (write : WriteRequest) (result : WriteResult) :
    (resolveEnter state turn id write result).notificationCheckpoints = state.notificationCheckpoints := by
  unfold resolveEnter
  dsimp only
  split <;> rfl

@[spec_entry] theorem enterIssue_checkpoints (state : State) (turn : Turn) (due : Due)
    (editor : Editor.Inspection) :
    (serviceEnter state turn due editor).1.notificationCheckpoints =
      (enterIssue state turn due editor).map (fun issue =>
        (issue.id, issue.write, issue.due, { issue.state with notificationCheckpoints := [] })) ++
      state.notificationCheckpoints := by
  unfold enterIssue serviceEnter
  dsimp only [Id.run, Bind.bind, Pure.pure, Id.instMonad]
  repeat' first
    | rfl
    | (rw [resolveEnter_checkpoints]; rfl)
    | split

@[spec_entry] theorem enterIssue_before_due (state : State) (turn : Turn) (due : Due)
    (editor : Editor.Inspection) (early : due.occupied = false) :
    enterIssue state turn due editor = [] := by
  cases authority : state.enter <;>
    simp [enterIssue, enterIssuesFromEffects, serviceEnter, authority, early]

end Runner.WriteBoundary
