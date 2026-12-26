import Spec.Agent
import Spec.Broker.QueueHead
import Spec.Cli
import Spec.ControlExchange
import Spec.DirectorStatus
import Spec.Drain
import Spec.Extension
import Spec.Runner
import Spec.Runner.Delivery
import Spec.Runner.Checked
import Spec.Runtime

namespace Conformance

structure Delivery where
  key : Runner.OperationKey
  inputId : Nat
  kind : Input.Kind
  literal : String
  attempt : Nat
  startedAt : Nat
  clientExpires : Option Nat

structure DeliveryHost where
  nativeVersion : Option String
  planAvailable : Bool
  observation : Runner.Delivery.Observation

def deliveryTrace (invocation : Delivery) (host : DeliveryHost)
    (turns : List Runner.Delivery.Turn) :
    Except String (Runner.Delivery.Selection × List Runner.Delivery.StepView) := do
  let deadline := Runner.attemptDeadline invocation.startedAt invocation.clientExpires
  unless host.observation.remainingMs == deadline - invocation.startedAt do
    throw "delivery budget differs from the original attempt deadline"
  let capability := if host.planAvailable then
      Runner.Delivery.productionCapability host.observation.backend host.nativeVersion invocation.kind
    else ⟨host.nativeVersion, none, false⟩
  let choice ← Runner.Delivery.select capability host.observation invocation.kind invocation.literal
  let .ready program := choice | do
    unless turns.isEmpty do throw "delivery stages require a selected program"
    return (choice, [])
  let mut previous := invocation.startedAt
  for turn in turns do
    if turn.observation.now < previous then throw "delivery clock moved backwards"
    previous := turn.observation.now
  let active := Runner.Delivery.Active.start program invocation.key invocation.inputId
    invocation.attempt invocation.startedAt deadline
  return (choice, ← Runner.Delivery.replay active turns)

structure Operation where
  responsibility : Release.Responsibility
  usesSqlite : Bool
  required : List Release.HostFeature
  expected : List Release.ExpectedField

structure Host where
  available : List Release.HostFeature
  identities : List (String × ByteArray)

def operationMatches (operation : Operation) (host : Host) (role : Release.Role)
    (fields : List Release.ObservedField) : Bool :=
  role == Release.responsibilityOwner operation.responsibility &&
  Release.hostSupports host.available operation.usesSqlite operation.required &&
  Release.observationMatches host.identities operation.expected fields

inductive Scenario where
  | control
  | controlClient (starting : Bool) (deadlineNs : Nat)
  | controlServer
  | queueHead (recipient : Int)
  | delivery (invocation : Delivery)
  | operation (contract : Operation)
  | cli (argv : List ByteArray)
  | agentCommand (invocation : Agent.ShellInvocation)
  | runner (invocation : Runner.Scenario)
  | planning (invocation : Runner.Scenario)
  | writeBoundary (due : Runner.Due) (id : Runner.RequestId) (write : Runner.WriteRequest)
      (anchor : Runner.WriteBoundary.Anchor)
  | runtime (invocation : Runtime.Scenario)
  | directorStatus (platform : Lifecycle.HostPlatform) (uid : Nat)
  | drain (config : Drain.Config) (request : Drain.Request)
  | extension
  | agent

inductive World where
  | control (run : Events.Run) (service : ControlExchange.Service)
  | controlClient (request : ByteArray)
  | controlServer (state : Runtime.ControlSocket.ServerState)
  | queueHead (rows : List Storage.QueueHeadRow)
  | delivery (host : DeliveryHost)
  | operation (host : Host)
  | cli (host : Cli.HostEvidence)
  | agentCommand (policy : Backend.CommandPolicy)
  | runner (state : Runner.Checked.State)
  | boundary (state : Runner.State)
  | runtime (state : Runtime.State)
  | directorStatus (state : DirectorStatus.State)
  | drain (state : Drain.State)
  | extension (state : Extension.State)
  | agent (state : Agent.State)

def World.Reachable (state : Runner.State) : Prop :=
  ∃ history effects, Runner.Reachable history effects state

inductive Turn where
  | control (exchange : ControlExchange.Exchange)
  | controlClient (sample : Runtime.ControlSocket.ClientSample)
  | controlServer (event : Runtime.ControlSocket.ServerEvent)
  | delivery (input : Runner.Delivery.Turn)
  | runner (input : Runner.Checked.Turn)
  | writeBoundary (turn : Runner.Turn) (evidence : Runner.WriteBoundary.Evidence)
  | runtime (input : Runtime.Turn)
  | directorStatus (input : DirectorStatus.Turn)
  | drain (round : Drain.Round)
  | extension (now : Nat) (input : Extension.Input) (host : Extension.HostEvidence)
  | agent (now : Nat) (input : Agent.Input) (host : Agent.HostEvidence)

inductive Observation where
  | control (result : Except String ControlExchange.Result)
  | controlClient (result : Except String (Option Runtime.ControlSocket.ClientReply))
  | controlServer (result : Runtime.ControlSocket.ServerOutcome)
  | queueHead (id : Option Int)
  | delivery (selection : Runner.Delivery.Selection) (steps : List Runner.Delivery.StepView)
  | operation (role : Release.Role) (fields : List Release.ObservedField)
  | cli (result : Cli.Transition)
  | agentCommand (result : Agent.CommandAuthorization)
  | runner (result : Runner.Observation)
  | planning (actual : Runner.Observation) (steps : List Runner.Planning.StepView)
  | writeBoundary (result : Except Runner.WriteBoundary.Failure Runner.State)
  | runtime (result : Runtime.Observation)
  | directorStatus (effects : List DirectorStatus.Effect) (final : DirectorStatus.State)
  | drain (result : Drain.Result)
  | extension (calls : List Extension.Transition)
  | agent (calls : List Agent.Transition)

private def session {State Result : Type}
    (invoke : State → Turn → Option (Nat × Result)) (successor : Result → State)
    (state : State) (since : Nat) : List Turn → Option (List Result)
  | [] => some []
  | turn :: rest => do
    let (now, result) ← invoke state turn
    guard (since ≤ now)
    let responses ← session invoke successor (successor result) now rest
    return result :: responses

def extensionTrace (state : Extension.State) (turns : List Turn) :
    Option (List Extension.Transition) :=
  session (fun current turn => match turn with
    | .extension now input host => some (now, Extension.step current input host)
    | _ => none) Extension.Transition.successor state 0 turns

def agentTrace (state : Agent.State) (turns : List Turn) : Option (List Agent.Transition) := do
  guard state.inheritedAuthority
  session (fun current turn => match turn with
    | .agent now input host => do
      match input with
      | .preview _ _ _ timestamp | .service _ _ timestamp _ => guard (now = timestamp)
      | .command _ => guard host.commandPolicy.isSome
      | _ => pure ()
      return (now, Agent.receive current input host)
    | _ => none) Agent.Transition.successor state 0 turns

def Accepts : Scenario → World → List Turn → Observation → Prop
  | .control, .control run service, [.control exchange], .control result =>
      ControlExchange.run run service exchange = result
  | .controlClient starting deadlineNs, .controlClient request, turns, .controlClient result =>
      ∃ samples, turns = samples.map Turn.controlClient ∧
        Runtime.ControlSocket.clientExchange starting request deadlineNs samples = result
  | .controlServer, .controlServer state, [.controlServer event], .controlServer result =>
      Runtime.ControlSocket.serverStep state event = result
  | .queueHead recipient, .queueHead rows, [], .queueHead id =>
      Broker.queuedHeadId recipient rows = id
  | .delivery invocation, .delivery host, turns, .delivery selection steps =>
      ∃ supplied, turns = supplied.map Turn.delivery ∧
        deliveryTrace invocation host supplied = .ok (selection, steps)
  | .operation contract, .operation host, [], .operation role fields =>
      operationMatches contract host role fields = true
  | .cli argv, .cli host, [], .cli observed => Cli.acceptsBytes argv host observed
  | .agentCommand invocation, .agentCommand policy, [], .agentCommand observed =>
      Agent.authorizeCommand invocation policy = observed
  | .runner invocation, .runner start, turns, .runner observed =>
      ∃ supplied, turns = supplied.map Turn.runner ∧
        Runner.Checked.Accepts invocation start supplied observed
  | .planning invocation, .runner start, turns, .planning actual steps =>
      ∃ raw, turns = raw.map Turn.runner ∧ Runner.Checked.Reachable start ∧
        Runner.Checked.replay invocation start raw = .ok (actual, steps)
  | .writeBoundary due id write anchor, .boundary state, [.writeBoundary turn evidence],
      .writeBoundary result =>
      Runner.WriteBoundary.consume state turn due id write anchor evidence = result
  | .runtime invocation, .runtime start, turns, .runtime observed =>
      ∃ supplied, turns = supplied.map Turn.runtime ∧
        Runtime.Accepts invocation start supplied observed
  | .directorStatus platform uid, .directorStatus start, turns, .directorStatus effects final =>
      ∃ supplied, turns = supplied.map Turn.directorStatus ∧
        DirectorStatus.verifyTrace platform uid start supplied effects = .ok final
  | .drain config request, .drain start, turns, .drain result =>
      ∃ rounds, turns = rounds.map Turn.drain ∧ Drain.run config start request rounds = .ok result
  | .extension, .extension start, turns, .extension calls =>
      extensionTrace start turns = some calls
  | .agent, .agent start, turns, .agent calls =>
      agentTrace start turns = some calls
  | _, _, _, _ => False

def checkCliDispatch (argv : List ByteArray) (host : Cli.HostEvidence) (observed : Cli.Transition) :
    Except String { checked : Cli.Transition // Accepts (.cli argv) (.cli host) [] (.cli checked) } := do
  let ⟨checked, accepted⟩ ← Cli.checkDispatch argv host observed
  return ⟨checked, accepted⟩

theorem planning_runner {invocation : Runner.Scenario} {start : Runner.Checked.State}
    {turns : List Turn} {actual : Runner.Observation} {steps : List Runner.Planning.StepView}
    (accepted : Accepts (.planning invocation) (.runner start) turns (.planning actual steps)) :
    Accepts (.runner invocation) (.runner start) turns (.runner actual) := by
  obtain ⟨raw, mapped, prior, trace⟩ := accepted
  exact ⟨raw, mapped, prior, by simp [Runner.Checked.check, trace]⟩

theorem runner_iff (invocation : Runner.Scenario) (start : Runner.Checked.State)
    (turns : List Runner.Checked.Turn) (observed : Runner.Observation) :
    Accepts (.runner invocation) (.runner start) (turns.map Turn.runner) (.runner observed) ↔
    Runner.Checked.Accepts invocation start turns observed := by
  have same (xs ys : List Runner.Checked.Turn) :
      xs.map Turn.runner = ys.map Turn.runner ↔ xs = ys := by
    induction xs generalizing ys with
    | nil => cases ys <;> simp
    | cons x xs ih => cases ys <;> simp [ih]
  simp [Accepts, same]

theorem runner_check_iff (invocation : Runner.Scenario) (start : Runner.Checked.State)
    (turns : List Runner.Checked.Turn) (observed : Runner.Observation) (prior : Runner.Checked.Reachable start) :
    Runner.Checked.check invocation start turns observed = .ok () ↔
      Accepts (.runner invocation) (.runner start) (turns.map Turn.runner) (.runner observed) := by
  rw [runner_iff]
  exact ⟨fun checked => ⟨prior, checked⟩, fun accepted => accepted.2⟩

theorem runner_history {invocation : Runner.Scenario} {start : Runner.Checked.State}
    {turns : List Runner.Checked.Turn} {observed : Runner.Observation}
    (accepted : Accepts (.runner invocation) (.runner start) (turns.map Turn.runner)
      (.runner observed)) :
    ∃ final, Runner.Trace start.planning.runner (turns.map Prod.fst) observed.effects final ∧ World.Reachable final ∧
      observed.visible = final.visible ∧ observed.status = final.status := by
  obtain ⟨final, steps, reached, checked, visible, status⟩ := ((runner_iff ..).mp accepted).history
  exact ⟨final.planning.runner, Runner.Planning.run_runner (Runner.Checked.run_checked checked).1,
    reached.runner, visible, status⟩

theorem runner_rejects_changed_effects {invocation : Runner.Scenario} {start : Runner.Checked.State}
    {turns : List Runner.Checked.Turn} {observed altered : Runner.Observation}
    (accepted : Accepts (.runner invocation) (.runner start) (turns.map Turn.runner)
      (.runner observed)) (changed : altered.effects ≠ observed.effects) :
    ¬ Accepts (.runner invocation) (.runner start) (turns.map Turn.runner) (.runner altered) := by
  intro other
  obtain ⟨_, first, _⟩ := runner_history accepted
  obtain ⟨_, second, _⟩ := runner_history other
  unfold Runner.Trace at first second
  exact changed (congrArg Prod.snd (Except.ok.inj (second.symm.trans first)))

attribute [spec_entry] Accepts deliveryTrace operationMatches World.Reachable extensionTrace agentTrace runner_iff runner_check_iff
  runner_history runner_rejects_changed_effects planning_runner

#print axioms runner_iff
#print axioms runner_check_iff
#print axioms runner_history
#print axioms runner_rejects_changed_effects

end Conformance

attribute [guide_entry] Conformance.operationMatches Conformance.runner_rejects_changed_effects
  Conformance.runner_check_iff Conformance.Accepts Conformance.World.Reachable
  Conformance.extensionTrace Conformance.agentTrace
