import Std
import Spec.Guide

namespace Messaging

structure Reservation where
  total : Nat
  written : Nat
  reservedAt : Int

inductive Status where
  | queued | sent | uncertain

structure Row where
  createdAt : Int
  status : Status
  reservation : Option Reservation

abbrev Rows := Nat → Option Row

def put (db : Rows) (id : Nat) (row : Row) : Rows :=
  fun i => if i = id then some row else db i

def Reserved (db : Rows) (i : Nat) (r : Reservation) : Prop :=
  ∃ t, db i = some ⟨t, .queued, some r⟩

def Only (db : Rows) (i : Nat) : Prop :=
  ∀ j r, Reserved db j r → j = i

-- §6.2 Messaging, broker/messaging.rs QUEUED_HEAD. Integer ranks preserve timestamp order.
def Head (db : Rows) (i : Nat) : Prop :=
  ∃ t r, db i = some ⟨t, .queued, r⟩ ∧ Only db i ∧
    (r = none → ∀ j u s, db j = some ⟨u, .queued, s⟩ → t < u ∨ (t = u ∧ i ≤ j))

def Select (db : Rows) : Option Nat → Prop
  | some i => Head db i
  | none => ∀ i t r, db i ≠ some ⟨t, .queued, r⟩

structure Plan where
  recipient : Nat
  owner : Nat
  id : Nat
  reservation : Reservation

def Plan.part (p : Plan) := p.reservation.written + 1

def Plan.next (p : Plan) : Plan :=
  { p with reservation := { p.reservation with written := p.part } }

inductive Live where
  | idle (owner : Nat)
  | planned (plan : Plan)
  | writing (plan : Plan)
  | pending (plan : Plan) (completedAt : Int)
  | fenced
  | down

structure Observation where
  owner : Nat
  ownerVerified : Bool
  exclusive : Bool
  zeroBytes : Bool
  rollbackConfirmed : Bool

def Observation.owns (obs : Observation) (owner : Nat) : Prop :=
  obs.owner = owner ∧ obs.ownerVerified = true ∧ obs.exclusive = true

-- §6.9 Message accounting, PreviewReservation::validate and PendingAccounting::retry.
structure Matches (recipient : Nat) (db : Rows) (p : Plan) (t : Int) (obs : Observation) : Prop where
  target : p.recipient = recipient
  owns : obs.owns p.owner
  row : db p.id = some ⟨t, .queued, some p.reservation⟩
  head : Head db p.id

inductive Ack where
  | confirmed | lost

def Ack.resume (ack : Ack) (next : Live) : Live :=
  match ack with
  | .confirmed => next
  | .lost => .fenced

inductive Failure where
  | ambiguousCommit | ownerMismatch | permanent | failedRelease | rollbackFailure

inductive Event where
  | insert (id : Nat) (createdAt : Int) (ack : Ack)
  | reserve (p : Plan) (ack : Ack)
  | write (id part : Nat)
  | suffix
  | zero
  | release (ack : Ack)
  | complete (id part : Nat)
  | contention
  | account (plan : Plan) (ack : Ack)
  | interrupted (ack : Ack)
  | fence (why : Failure)
  | crash
  | retire (ack : Ack)
  | restart

-- A write starts at the first possible effect. A proven zero-byte attempt takes
-- the zero or release edge instead. Completing a suffix never starts a new attempt.
inductive Step (recipient : Nat) : Rows → Live → Event → Rows → Live → Prop where
  | insert {db : Rows} (fresh : db i = none) :
      Step recipient db l (.insert i t ack) (put db i ⟨t, .queued, none⟩) l
  | insertLost (fresh : db i = none) :
      Step recipient db l (.insert i t .lost) db l
  | reserve {obs : Observation} (head : Head db p.id) (fresh : db p.id = some ⟨t, .queued, none⟩)
      (target : p.recipient = recipient) (owns : obs.owns p.owner)
      (positive : 0 < p.reservation.total) (start : p.reservation.written = 0) :
      Step recipient db (.idle p.owner) (.reserve p ack)
        (put db p.id ⟨t, .queued, some p.reservation⟩) (ack.resume (.planned p))
  | write (check : Matches recipient db p t obs) :
      Step recipient db (.planned p) (.write p.id p.part) db (.writing p)
  | suffix (check : Matches recipient db p t obs) :
      Step recipient db (.writing p) .suffix db (.writing p)
  | zero (check : Matches recipient db p t obs) (proof : obs.zeroBytes = true)
      (prior : 0 < p.reservation.written) :
      Step recipient db (.planned p) .zero db (.planned p)
  | release (check : Matches recipient db p t obs) (proof : obs.zeroBytes = true)
      (fresh : p.reservation.written = 0) :
      Step recipient db (.planned p) (.release ack)
        (put db p.id ⟨t, .queued, none⟩) (ack.resume (.idle p.owner))
  | complete (check : Matches recipient db p t obs) :
      Step recipient db (.writing p) (.complete p.id p.part) db (.pending p completedAt)
  | contention {obs : Observation} (rolledBack : obs.rollbackConfirmed = true) :
      Step recipient db (.pending p atTime) .contention db (.pending p atTime)
  | intermediate (check : Matches recipient db p t obs) (more : p.part < p.reservation.total) :
      Step recipient db (.pending p atTime) (.account p ack)
        (put db p.id ⟨t, .queued, some p.next.reservation⟩) (ack.resume (.planned p.next))
  | final (check : Matches recipient db p t obs) (last : p.part = p.reservation.total) :
      Step recipient db (.pending p atTime) (.account p ack)
        (put db p.id ⟨t, .sent, none⟩) (ack.resume (.idle p.owner))
  | interrupted (check : Matches recipient db p t obs) :
      Step recipient db (.writing p) (.interrupted ack)
        (put db p.id ⟨t, .uncertain, none⟩) (ack.resume (.idle p.owner))
  -- Lost acknowledgments above retain the committed update. The old durable
  -- branch of an ambiguous commit fences with the original rows.
  | fence : Step recipient db l (.fence why) db .fenced
  | crash : Step recipient db l .crash db .down
  | retire {obs : Observation} (verified : obs.ownerVerified = true) (exclusive : obs.exclusive = true)
      (row : db i = some ⟨t, .queued, some r⟩) :
      Step recipient db l (.retire ack) (put db i ⟨t, .uncertain, none⟩) .down
  | restart {obs : Observation} (verified : obs.owns owner) (clean : ∀ i r, ¬Reserved db i r) :
      Step recipient db .down .restart db (.idle owner)

inductive Reachable (recipient : Nat) : List Event → Rows → Live → Prop where
  | initial : Reachable recipient [] (fun _ => none) (.idle owner)
  | step : Reachable recipient h db l → Step recipient db l e db' l' →
      Reachable recipient (e :: h) db' l'

variable {db db' : Rows} {p : Plan} {obs : Observation} {ack : Ack}
  {recipient i j : Nat} {r : Reservation} {t : Int} {l l' : Live} {e : Event} {h : List Event}

def attempts (i n : Nat) : List Event → Nat
  | [] => 0
  | .write j m :: h => if i = j ∧ n = m then attempts i n h + 1 else attempts i n h
  | _ :: h => attempts i n h

def Delivered (h : List Event) (i total : Nat) : Prop :=
  ∀ n, 0 < n → n ≤ total → Event.complete i n ∈ h

private theorem Head.only (head : Head db i) : Only db i := by
  obtain ⟨_, _, _, only, _⟩ := head
  exact only

private theorem Only.put (only : Only db i) (row : Row) : Only (put db i row) i := by
  rintro j r ⟨t, hj⟩
  by_cases ne : j = i
  · exact ne
  · exact only j r ⟨t, by simpa [Messaging.put, ne] using hj⟩

private def Unique (db : Rows) := ∀ i r, Reserved db i r → Only db i

private theorem Only.unique (only : Only db i) : Unique db := by
  intro j r hj
  exact (only j r hj).symm ▸ only

private theorem unique (reach : Reachable recipient h db l) : Unique db := by
  induction reach with
  | initial => simp [Unique, Reserved]
  | step _ step ih =>
    cases step with
    | insert =>
      rintro i r ⟨t, hi⟩ j s ⟨u, hj⟩
      unfold put at hi hj
      split at hi
      · simp at hi
      split at hj
      · simp at hj
      · exact ih i r ⟨t, hi⟩ j s ⟨u, hj⟩
    | reserve head => exact (head.only.put _).unique
    | release check | intermediate check | final check | interrupted check =>
      exact (check.head.only.put _).unique
    | retire _ _ row => exact ((ih _ _ ⟨_, row⟩).put _).unique
    | _ => exact ih

theorem reservation_unique (reach : Reachable recipient h db l)
    (row : Reserved db i r) : Only db i :=
  unique reach i r row

theorem reserved_head (reach : Reachable recipient h db l)
    (row : Reserved db i r) : Select db (some i) := by
  obtain ⟨t, found⟩ := row
  exact ⟨t, some r, found, reservation_unique reach ⟨t, found⟩, by simp⟩

theorem insert_preserves_head (reach : Reachable recipient h db l)
    (row : Reserved db i r) (fresh : db j = none) (u : Int) :
    Select (put db j ⟨u, .queued, none⟩) (some i) := by
  apply reserved_head (reach.step (.insert (t := u) (ack := .confirmed) fresh)) (r := r)
  obtain ⟨t, found⟩ := row
  have ne : i ≠ j := by rintro rfl; simp [fresh] at found
  exact ⟨t, by simp [put, ne, found]⟩

theorem terminal_excluded {row : Row} (found : db i = some row) (terminal : row.status ≠ .queued) :
    ¬Select db (some i) := by
  rintro ⟨t, r, head, _⟩
  rw [found] at head
  exact terminal (by rw [Option.some.inj head])

def SentEvidence (h : List Event) (i : Nat) : Prop :=
  ∃ p ack, Event.account p ack ∈ h ∧ p.id = i ∧ p.part = p.reservation.total ∧
    Delivered h i p.reservation.total

private def Planned (l : Live) := ∃ p, l = .planned p
private def Pending (l : Live) := ∃ p time, l = .pending p time

private structure Progress (h : List Event) (l : Live) (i : Nat) (r : Reservation) : Prop where
  valid : r.written < r.total
  future : ∀ n, r.written + 1 < n → attempts i n h = 0
  clean : Planned l → attempts i (r.written + 1) h = 0
  delivered : Delivered h i r.written
  pending : Pending l → Event.complete i (r.written + 1) ∈ h

private def Safe (h : List Event) (l : Live) (i : Nat) : Option Row → Prop
  | none | some ⟨_, .queued, none⟩ => ∀ n, 0 < n → attempts i n h = 0
  | some ⟨_, .queued, some r⟩ => Progress h l i r
  | some ⟨_, .sent, none⟩ => SentEvidence h i
  | some ⟨_, .uncertain, none⟩ => True
  | _ => False

private def Invariant (h : List Event) (db : Rows) (l : Live) :=
  ∀ i, Safe h l i (db i)

private theorem Delivered.keep {total : Nat} (done : Delivered h i total) :
    Delivered (e :: h) i total :=
  fun n pos le => List.mem_cons_of_mem _ (done n pos le)

private theorem Progress.completed {time : Int} (old : Progress h (.pending p time) i r) :
    Delivered h i (r.written + 1) := by
  intro n pos le
  by_cases last : n = r.written + 1
  · rw [last]
    exact old.pending ⟨p, time, rfl⟩
  · exact old.delivered n pos (by omega)

private theorem Invariant.progress (inv : Invariant h db l)
    (row : db i = some ⟨t, .queued, some r⟩) : Progress h l i r := by
  have atRow := inv i
  rw [row] at atRow
  exact atRow

private theorem Invariant.keep (inv : Invariant h db l)
    (counts : ∀ n, attempts i n (e :: h) = attempts i n h)
    (mode : ∀ r, Reserved db i r → (Planned l' → Planned l) ∧ (Pending l' → Pending l)) :
    Safe (e :: h) l' i (db i) := by
  have atRow := inv i
  match row : db i with
  | none | some ⟨_, .queued, none⟩ =>
    rw [row] at atRow
    intro n pos
    rw [counts]
    exact atRow n pos
  | some ⟨t, .queued, some r⟩ =>
    have old := inv.progress row
    obtain ⟨planned, pending⟩ := mode r ⟨t, row⟩
    exact ⟨old.valid, fun n hn => (counts n).trans (old.future n hn),
      fun hp => (counts _).trans (old.clean (planned hp)), old.delivered.keep,
      fun hp => List.mem_cons_of_mem _ (old.pending (pending hp))⟩
  | some ⟨_, .sent, none⟩ =>
    rw [row] at atRow
    obtain ⟨plan, ack, commit, target, last, done⟩ := atRow
    exact ⟨plan, ack, List.mem_cons_of_mem _ commit, target, last, done.keep⟩
  | some ⟨_, .uncertain, none⟩ => trivial
  | some ⟨_, .uncertain, some _⟩ | some ⟨_, .sent, some _⟩ =>
    rw [row] at atRow
    exact False.elim atRow

private theorem Invariant.focus (inv : Invariant h db l) (only : Only db i)
    (unchanged : ∀ j, j ≠ i → db' j = db j)
    (counts : ∀ j, j ≠ i → ∀ n, attempts j n (e :: h) = attempts j n h)
    (atRow : Safe (e :: h) l' i (db' i)) : Invariant (e :: h) db' l' := by
  intro j
  by_cases same : j = i
  · exact same.symm ▸ atRow
  · rw [unchanged j same]
    exact inv.keep (counts j same) fun r row => False.elim (same (only j r row))

private theorem Invariant.update {row : Row} (inv : Invariant h db l) (only : Only db i)
    (counts : ∀ j n, attempts j n (e :: h) = attempts j n h)
    (atRow : Safe (e :: h) l' i (some row)) : Invariant (e :: h) (put db i row) l' := by
  apply inv.focus only (fun j ne => by simp [put, ne]) (fun j _ => counts j)
  simpa [put] using atRow

private theorem Invariant.unreserved (inv : Invariant h db l)
    (row : db i = some ⟨t, .queued, none⟩) : ∀ n, 0 < n → attempts i n h = 0 := by
  have old := inv i
  rw [row] at old
  exact old

private theorem noPending (ack : Ack) (p : Plan) : ¬Pending (ack.resume (.planned p)) := by
  cases ack <;> simp [Ack.resume, Pending]

private theorem invariant (reach : Reachable recipient h db l) : Invariant h db l := by
  induction reach with
  | initial => exact fun _ _ _ => rfl
  | step before step ih =>
    cases step with
    | insert fresh =>
      intro j
      unfold put
      split
      · subst j
        rename_i i _ _
        have old := ih i
        rw [fresh] at old
        exact old
      · exact ih.keep (fun _ => rfl) fun _ _ => ⟨id, id⟩
    | reserve head fresh _ _ positive start =>
      apply ih.update head.only (fun _ _ => rfl)
      have old := ih.unreserved fresh
      refine ⟨by omega, fun n hn => old n (by omega), fun _ => old _ (by omega), ?_, ?_⟩
      · intro n pos le
        omega
      · exact fun hp => False.elim (noPending _ _ hp)
    | write check =>
      apply ih.focus check.head.only (fun _ _ => rfl) (fun j ne n => by simp [attempts, ne])
      rw [check.row]
      have old := ih.progress check.row
      refine ⟨old.valid, ?_, by simp [Planned], old.delivered.keep, by simp [Pending]⟩
      intro n hn
      simp [attempts, Plan.part, Nat.ne_of_gt hn, old.future n hn]
    | release check _ fresh =>
      apply ih.update check.head.only (fun _ _ => rfl)
      have old := ih.progress check.row
      intro n pos
      by_cases first : n = 1
      · rw [first]
        simpa [fresh, attempts] using old.clean ⟨_, rfl⟩
      · exact old.future n (by omega)
    | complete check =>
      apply ih.focus check.head.only (fun _ _ => rfl) (fun _ _ _ => rfl)
      rw [check.row]
      have old := ih.progress check.row
      exact ⟨old.valid, old.future, by simp [Planned], old.delivered.keep,
        fun _ => List.mem_cons_self⟩
    | intermediate check more =>
      apply ih.update check.head.only (fun _ _ => rfl)
      have old := ih.progress check.row
      refine ⟨more, fun n hn => old.future n (Nat.lt_trans (Nat.lt_succ_self _) hn),
        fun _ => old.future _ (Nat.lt_succ_self _), old.completed.keep, ?_⟩
      exact fun hp => False.elim (noPending _ _ hp)
    | final check last =>
      apply ih.update check.head.only (fun _ _ => rfl)
      have old := ih.progress check.row
      exact ⟨_, _, List.mem_cons_self, rfl, last, last ▸ old.completed.keep⟩
    | interrupted check =>
      exact ih.update check.head.only (fun _ _ => rfl) trivial
    | retire _ _ row =>
      exact ih.update (reservation_unique before ⟨_, row⟩) (fun _ _ => rfl) trivial
    | fence | crash | restart =>
      exact fun _ => ih.keep (fun _ => rfl) fun _ _ => by simp [Planned, Pending]
    | insertLost | suffix | zero | contention =>
      exact fun _ => ih.keep (fun _ => rfl) fun _ _ => ⟨id, id⟩

theorem reserved_progress (reach : Reachable recipient h db l) (row : Reserved db i r) :
    r.written < r.total := by
  obtain ⟨_, found⟩ := row
  exact ((invariant reach).progress found).valid

theorem at_most_one_attempt (reach : Reachable recipient h db l) (id part : Nat) :
    attempts id part h ≤ 1 := by
  induction reach with
  | initial => exact Nat.zero_le _
  | step before step ih =>
    cases step with
    | write check =>
      rw [attempts]
      split
      · next equal =>
        rw [equal.1, equal.2]
        have old := (invariant before).progress check.row
        rw [Plan.part, old.clean ⟨_, rfl⟩]
        exact Nat.le_refl _
      · exact ih
    | _ => exact ih

theorem sent_delivered (reach : Reachable recipient h db l)
    (row : db i = some ⟨t, .sent, reservation⟩) :
    reservation = none ∧ SentEvidence h i := by
  have old := invariant reach i
  rw [row] at old
  cases reservation with
  | some => exact False.elim old
  | none => exact ⟨rfl, old⟩

theorem selection_unique {a b : Option Nat} (first : Select db a) (second : Select db b) :
    a = b := by
  cases a with
  | none =>
    cases b with
    | none => rfl
    | some j =>
      obtain ⟨t, r, row, _⟩ := second
      exact False.elim (first j t r row)
  | some i =>
    obtain ⟨t, r, row, only, least⟩ := first
    cases b with
    | none => exact False.elim (second i t r row)
    | some j =>
      obtain ⟨u, s, other, uniqueHead, oldest⟩ := second
      congr 1
      cases r with
      | some _ => exact uniqueHead i _ ⟨t, row⟩
      | none =>
        cases s with
        | some _ => exact (only j _ ⟨u, other⟩).symm
        | none =>
          have left := least rfl j _ _ other
          have right := oldest rfl i _ _ row
          omega

private def sample : Plan := ⟨2, 3, 1, ⟨2, 0, 10⟩⟩
private def owner : Observation := ⟨3, true, true, false, true⟩
private def single (r : Option Reservation) := put (fun _ => none) 1 ⟨5, .queued, r⟩

private theorem sampleHead (r : Option Reservation) : Head (single r) 1 := by
  refine ⟨5, r, rfl, ?_, ?_⟩
  · rintro j s ⟨u, row⟩
    by_cases same : j = 1
    · exact same
    · simp [single, put, same] at row
  · intro _ j u s row
    by_cases same : j = 1
    · simp [single, put, same] at row
      exact Or.inr ⟨row.1, by omega⟩
    · simp [single, put, same] at row

private theorem sampleCheck (p : Plan) (recipient : p.recipient = 2)
    (ownerId : p.owner = 3) (id : p.id = 1) :
    Matches 2 (single (some p.reservation)) p 5 owner :=
  ⟨recipient, ⟨ownerId.symm, rfl, rfl⟩, by rw [id]; rfl, by rw [id]; exact sampleHead _⟩

private theorem single_update (old new : Option Reservation) :
    put (single old) 1 ⟨5, .queued, new⟩ = single new := by
  funext j
  by_cases same : j = 1 <;> simp [put, single, same]

theorem multipart_crash_retirement :
    ∃ h db, Reachable 2 h (single (some sample.next.reservation)) (.pending sample.next 15) ∧
      Reachable 2 (.retire .confirmed :: .crash :: .contention :: h) db .down ∧
      db 1 = some ⟨5, .uncertain, none⟩ ∧ Event.account sample .confirmed ∈ h ∧
      Delivered h 1 2 ∧ attempts 1 1 h = 1 ∧ attempts 1 2 h = 1 := by
  have inserted := (Reachable.initial (recipient := 2) (owner := 3)).step
    (.insert (i := 1) (t := 5) (ack := .confirmed) rfl)
  have reserved := inserted.step (.reserve (p := sample) (obs := owner) (ack := .confirmed)
    (sampleHead none) rfl rfl ⟨rfl, rfl, rfl⟩ (by decide) rfl)
  change Reachable 2 _ (put (single none) 1 ⟨5, .queued, some sample.reservation⟩) _ at reserved
  rw [single_update] at reserved
  have first := sampleCheck sample rfl rfl rfl
  have complete := (reserved.step (.write first)).step (.complete (completedAt := 12) first)
  have committed := complete.step (.intermediate (ack := .confirmed) first (by decide))
  change Reachable 2 _ (put (single _) 1 ⟨5, .queued, some sample.next.reservation⟩) _ at committed
  rw [single_update] at committed
  have last := sampleCheck sample.next rfl rfl rfl
  have pending := (committed.step (.write last)).step (.complete (completedAt := 15) last)
  have crashed := (pending.step (.contention (obs := owner) rfl)).step .crash
  have retired := crashed.step (.retire (obs := owner) (i := 1) (t := 5)
    (r := sample.next.reservation) (ack := .confirmed) rfl rfl rfl)
  refine ⟨_, _, pending, retired, rfl, by simp, ?_, rfl, rfl⟩
  intro n pos le
  have parts : n = 1 ∨ n = 2 := by omega
  rcases parts with rfl | rfl <;> simp [sample, Plan.next, Plan.part]

attribute [spec_entry] Select Reachable reservation_unique reserved_progress reserved_head
  selection_unique insert_preserves_head terminal_excluded at_most_one_attempt sent_delivered
  multipart_crash_retirement

#print axioms reservation_unique
#print axioms reserved_progress
#print axioms reserved_head
#print axioms insert_preserves_head
#print axioms terminal_excluded
#print axioms selection_unique
#print axioms at_most_one_attempt
#print axioms sent_delivered
#print axioms multipart_crash_retirement

end Messaging

attribute [guide_entry] Messaging.Select Messaging.Reachable Messaging.reservation_unique
  Messaging.at_most_one_attempt Messaging.sent_delivered
