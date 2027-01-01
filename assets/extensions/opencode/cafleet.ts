import { Plugin } from "@opencode/plugin"
import { execFile } from "node:child_process"
import { randomUUID } from "node:crypto"
import { accessSync, constants, readFileSync, statSync, watch } from "node:fs"
import { fileURLToPath } from "node:url"

const GOAL_PREFIX = "[cafleet goal] "
const CONTINUE_PREFIX = `${GOAL_PREFIX}Continue working toward the active goal: `
const MEMBER_REFUSAL = "cafleet tools run only in a Director session"
const SETUP_FIX = "run 'cafleet setup --coding-agent opencode'"
const ENTRY_KEY = "cafleet-goal"
const GENERATION_KEY = "cafleetGoalGeneration"
const WAKE_KEY = "cafleetWake"
const IDLE_LIMIT = 3
const CONTINUATION_LIMIT = 50
const VERIFY_TIMEOUT_MS = 10_000
const LOOKUP_TIMEOUT_MS = 2_000
const FETCH_PROMPT = /^\[cafleet #[1-9][0-9]* from #[1-9][0-9]*\] resume your work if something was running \| fetch(?![\s\S])/

type Status = "active" | "paused" | "complete"

interface Goal {
  objective: string
  status: Status
  generation: number
  continuations: number
  idle_streak: number
}

interface EventData {
  sessionID: string
  inboxID?: string
  messageID?: string
  reason?: string
}

interface WakeDelivery {
  wake_id: number
  goal_generation: number
}

interface PendingWake {
  inboxID: string
  delivery: WakeDelivery
  receipt?: string
}

interface WakeAttachment {
  inboxID: string
  goalGeneration: number
}

interface ManagedGoal {
  sessionID: string
  generation: number
  admitting?: WakeDelivery
  pending?: PendingWake
}

interface WakeStatus {
  enabled: boolean
  generation: number
  active: boolean
  pending: boolean
  held: boolean
  acknowledged?: boolean
}

class WakeUnavailable extends Error {}
class WakeConflict extends Error {}

interface WakeResponse<T> {
  data: T
  provenance?: { member_id: number; run_id: number | null; operator: boolean }
}

function wakeResponse<T>(stdout: string, stderr: string, failure: Error | null): WakeResponse<T> {
  const diagnostic = stderr.split("\n").map(line => line.replace(/^Error: /, "").trim())
    .find(line => line.startsWith("{"))
  const source = stdout.trim() || diagnostic
  if (!source) {
    if (stderr.includes("unrecognized subcommand 'agent'") ||
        stderr.includes("unexpected argument '--params'")) {
      throw new WakeUnavailable("installed CLI does not support managed wake")
    }
    throw failure ?? new Error("CAFleet wake returned no result")
  }
  const response = JSON.parse(source)
  if (response.error) {
    const { code, message } = response.error
    if (code === "unsupported" || (
      code === "forbidden" && typeof message === "string" &&
      message.startsWith("forbidden: peer is outside the selected database's registered native sessions")
    )) throw new WakeUnavailable(message)
    if (code === "conflict") throw new WakeConflict(message)
    throw new Error(message)
  }
  if (failure || response.data === undefined) throw failure ?? new Error("CAFleet wake response has no data")
  return response
}

function managedWakeResponse<T>(database: string, operation: string, parameters: object, expanded = false): Promise<WakeResponse<T>> {
  const args = [
    ...databaseArgs(database), "agent", operation, "--params", JSON.stringify(parameters),
    "--request-id", randomUUID(), ...(expanded ? ["--json"] : []),
  ]
  return new Promise((resolve, reject) => {
    execFile(recordedExecutable(), args, { timeout: VERIFY_TIMEOUT_MS }, (error, stdout, stderr) => {
      try {
        resolve(wakeResponse<T>(stdout, stderr, error))
      } catch (cause) {
        reject(cause)
      }
    })
  })
}

async function managedWake<T>(database: string, operation: string, parameters: object): Promise<T> {
  return (await managedWakeResponse<T>(database, operation, parameters)).data
}

function lookupContext(executable: string, prompt: string, sessionId: string, turnId: string): Promise<string | undefined> {
  return new Promise((resolve) => {
    if (executable !== recordedExecutable()) return resolve(undefined)
    const child = execFile(executable, ["internal-lookup", "opencode"], { timeout: LOOKUP_TIMEOUT_MS }, (error, stdout) => {
      if (error) return resolve(undefined)
      try {
        const response = JSON.parse(stdout)
        resolve(typeof response?.context === "string" && Object.keys(response).length === 1 ? response.context : undefined)
      } catch {
        resolve(undefined)
      }
    })
    if (!child.stdin) {
      child.kill()
      return resolve(undefined)
    }
    child.stdin.once("error", () => resolve(undefined))
    child.stdin.end(JSON.stringify({ prompt, session_id: sessionId, turn_id: turnId }))
  })
}

interface DirectorInput {
  director_id: number
  database_url?: string
}

interface GoalToolInput extends DirectorInput {
  wake_receipt?: string
}

interface ToolContext {
  readonly sessionID: string
  readonly agent: string
  readonly messageID: string
  readonly id: string
}

const result = (value: Goal | null | { ok: true } | { ok: false; error: string }) => ({
  content: JSON.stringify(value),
})

function recordedExecutable(): string {
  const record = fileURLToPath(new URL("./cafleet.executable", import.meta.url))
  try {
    const target = new TextDecoder("utf-8", { fatal: true }).decode(readFileSync(record)).trim()
    if (!statSync(target).isFile()) throw new Error(`${target} is not a file`)
    accessSync(target, constants.X_OK)
    return target
  } catch (error) {
    throw new Error(`executable record ${record}: ${(error as Error).message}; ${SETUP_FIX}`)
  }
}

const databaseArgs = (databaseURL?: string) => (databaseURL ? ["--database-url", databaseURL] : [])

/** Resolves to undefined when `director_id` is a root Director, otherwise to the member refusal. */
function directorRefusal({ director_id, database_url }: DirectorInput): Promise<string | undefined> {
  const args = [...databaseArgs(database_url), "member", "show", String(director_id), "--json"]
  let executable: string
  try {
    executable = recordedExecutable()
  } catch (error) {
    return Promise.resolve((error as Error).message)
  }
  return new Promise((resolve) => {
    execFile(executable, args, { timeout: VERIFY_TIMEOUT_MS }, (error, stdout, stderr) => {
      if (!error) {
        try {
          if (JSON.parse(stdout).kind === "director") return resolve(undefined)
        } catch {}
      }
      resolve(`${MEMBER_REFUSAL}: ${String(stderr).trim() || (error?.message ?? "")}`)
    })
  })
}

const directorProperties = {
  director_id: { type: "integer", description: "The Director's literal member ID." },
  database_url: {
    type: "string",
    description: "The fleet's database URL when the Director's DATABASE URL line names one.",
  },
}

export default Plugin.define({
  id: "cafleet",
  async setup(ctx) {
    const continuationGenerations = new Map<string, number>()
    const awaitingProgress = new Set<string>()
    const touched = new Set<string>()
    const goalChains = new Map<string, Promise<void>>()
    const attachedWakes = new Map<string, { wake?: WakeAttachment }>()
    const wakeDatabase = process.env.CAFLEET_WAKE_DATABASE_URL
    const wakeSignal = process.env.CAFLEET_WAKE_SIGNAL
    const lookupExecutable = process.env.CAFLEET_LOOKUP_EXE
    const managedKey = wakeSignal && `wake/${wakeSignal}`
    const wakeDiagnostics = new Map<string, string>()

    function wakeDiagnostic(sessionID: string, reason: string) {
      if (wakeDiagnostics.get(sessionID) === reason) return
      wakeDiagnostics.set(sessionID, reason)
      console.warn(`[cafleet wake] ${sessionID}: ${reason}`)
    }

    async function readManaged(): Promise<ManagedGoal | undefined> {
      if (!managedKey) return undefined
      return (await ctx.storage.get(managedKey)) as unknown as ManagedGoal | undefined
    }

    async function writeManaged(managed: ManagedGoal) {
      if (!managedKey) throw new Error("missing CAFleet wake storage key")
      await ctx.storage.set(managedKey, managed as never)
    }

    function canConsumeWake(status: WakeStatus, delivery: WakeDelivery) {
      return status.acknowledged !== true &&
        (!status.enabled || (status.active && status.generation === delivery.goal_generation))
    }

    async function acknowledgeWake(database: string, managed: ManagedGoal, pending: PendingWake) {
      try {
        const { acknowledged } = await managedWake<{ acknowledged: boolean }>(database, "wake-ack", {
          ...pending.delivery,
          native_confirmation: true,
        })
        if (acknowledged !== true) throw new Error("CAFleet wake acknowledgment was not confirmed")
      } catch (error) {
        if (error instanceof WakeConflict) return false
        throw error
      }
      await writeManaged({ ...managed, pending: undefined })
      attachedWakes.delete(managed.sessionID)
      return true
    }

    async function readWakeStatus(database: string, sessionID: string, managed?: ManagedGoal) {
      const delivery = managed?.pending?.delivery ?? managed?.admitting
      let status: WakeStatus
      try {
        status = await managedWake<WakeStatus>(database, "wake-status", delivery ? { delivery } : {})
      } catch (cause) {
        if (!(cause instanceof WakeUnavailable) || managed?.pending || managed?.admitting) throw cause
        if (managed && managedKey) await ctx.storage.remove(managedKey)
        wakeDiagnostic(sessionID, cause.message)
        return undefined
      }
      if (managed && delivery && status.acknowledged === true) {
        managed = managed.pending
          ? { ...managed, pending: undefined }
          : { ...managed, admitting: undefined }
        await writeManaged(managed)
      }
      return { status, managed }
    }

    async function fallBackWhenDisabled(sessionID: string, status: WakeStatus, current?: ManagedGoal) {
      if (status.enabled) return false
      if (status.held || current?.pending || current?.admitting) {
        wakeDiagnostic(sessionID, "managed wake disabled with a submission awaiting reconciliation")
        return false
      }
      if (current && managedKey) await ctx.storage.remove(managedKey)
      wakeDiagnostic(sessionID, "managed wake is disabled")
      return true
    }

    async function changeManagedGoal(sessionID: string, active: boolean, start = false) {
      if (!wakeDatabase || !managedKey) return false
      const saved = await readManaged()
      if (saved && saved.sessionID !== sessionID) {
        wakeDiagnostic(sessionID, "managed wake belongs to another native session")
        return false
      }
      const reconciled = await readWakeStatus(wakeDatabase, sessionID, saved)
      if (!reconciled) return false
      const { status, managed: current } = reconciled
      if (await fallBackWhenDisabled(sessionID, status, current)) return false
      if (!status.enabled) {
        if (active) throw new Error("managed wake is disabled with a submission awaiting reconciliation")
        return true
      }
      const { generation } = await managedWake<{ generation: number }>(wakeDatabase, "wake-goal", {
        expected_generation: status.generation, active, replace: active, start,
      })
      await writeManaged({ ...current, sessionID, generation })
      wakeDiagnostics.delete(sessionID)
      return true
    }

    async function pollManaged(sessionID: string) {
      if (!wakeDatabase) return false
      const saved = await readManaged()
      if (saved?.sessionID !== sessionID) return false
      const goal = await readGoal(sessionID)
      if (goal?.status !== "active" && !saved.pending && !saved.admitting) return true
      const reconciled = await readWakeStatus(wakeDatabase, sessionID, saved)
      if (!reconciled?.managed) return false
      const { status, managed } = reconciled
      if (await fallBackWhenDisabled(sessionID, status, managed)) return false
      if (!status.enabled || goal?.status !== "active") return true
      if (status.held || managed.pending || managed.admitting) {
        wakeDiagnostic(sessionID, "submission is awaiting verified native consumption")
        return true
      }
      if (!status.active || status.generation !== managed.generation) {
        wakeDiagnostic(sessionID, "managed goal binding changed; resume the native goal to reconcile")
        return true
      }
      if (!status.pending) {
        return true
      }
      const result = await managedWake<{ wake: { wake_id: number; sequences: number[] } | null }>(
        wakeDatabase, "wake-poll", { goal_generation: managed.generation, frontend_ready: true },
      )
      if (!result.wake) return true
      const delivery = { wake_id: result.wake.wake_id, goal_generation: managed.generation }
      await writeManaged({ ...managed, admitting: delivery })
      const { submitted } = await managedWake<{ submitted: boolean }>(wakeDatabase, "wake-submit", delivery)
      if (!submitted) {
        await writeManaged(managed)
        return true
      }
      const receipt = randomUUID()
      const item = await ctx.session.synthetic({
        sessionID,
        text: `${CONTINUE_PREFIX}${goal.objective}. CAFleet wake sequences: ${result.wake.sequences.join(", ")}. ` +
          `Pass wake_receipt=${receipt} and database_url=${JSON.stringify(wakeDatabase)} ` +
          "to cafleet_goal_progress or cafleet_goal_complete.",
        delivery: "queue",
        resume: true,
        metadata: { [GENERATION_KEY]: goal.generation, [WAKE_KEY]: delivery },
      })
      await writeManaged({ ...managed, pending: { inboxID: item.id, delivery, receipt } })
      return true
    }

    function serializeGoal<T>(sessionID: string, operation: () => Promise<T>): Promise<T> {
      const key = managedKey ?? sessionID
      const run = (goalChains.get(key) ?? Promise.resolve()).then(operation)
      function release() {
        if (goalChains.get(key) === tail) goalChains.delete(key)
      }
      const tail = run.then(release, release)
      goalChains.set(key, tail)
      return run
    }

    const storageKey = (sessionID: string) => `goal/${sessionID}`
    const generationKey = (sessionID: string) => `goal-generation/${sessionID}`
    const readGoal = async (sessionID: string) =>
      (await ctx.storage.get(storageKey(sessionID))) as unknown as Goal | undefined

    async function writeGoal(sessionID: string, goal: Goal) {
      await ctx.storage.set(storageKey(sessionID), goal as never)
      await ctx.session.instructions.entry.put({
        sessionID,
        key: ENTRY_KEY,
        value:
          `CAFleet goal (${goal.status}): ${goal.objective}\n` +
          "While the goal is active, keep working toward it; call cafleet_goal_progress after each step " +
          "and cafleet_goal_complete when it is achieved.",
      })
    }

    async function nextGeneration(sessionID: string) {
      const issued = ((await ctx.storage.get(generationKey(sessionID))) as unknown as number | undefined) ?? 0
      await ctx.storage.set(generationKey(sessionID), (issued + 1) as never)
      return issued + 1
    }

    async function clearGoal(sessionID: string) {
      if ((await readManaged())?.sessionID === sessionID) await changeManagedGoal(sessionID, false)
      await nextGeneration(sessionID)
      await ctx.storage.remove(storageKey(sessionID))
      await ctx.session.instructions.entry.remove({ sessionID, key: ENTRY_KEY })
    }

    async function touch(sessionID: string) {
      if (touched.has(sessionID)) return
      const goal = await readGoal(sessionID)
      if (goal?.status === "active") await writeGoal(sessionID, goal)
      touched.add(sessionID)
    }

    async function notice(sessionID: string, text: string, resume: boolean) {
      await ctx.session.synthetic({ sessionID, text: GOAL_PREFIX + text, delivery: "queue", resume })
    }

    async function queueContinuation(sessionID: string, goal: Goal) {
      const next = { ...goal, continuations: goal.continuations + 1 }
      await writeGoal(sessionID, next)
      const item = await ctx.session.synthetic({
        sessionID,
        text:
          `${CONTINUE_PREFIX}${goal.objective}. ` +
          "Call cafleet_goal_progress after each step and cafleet_goal_complete when it is achieved.",
        delivery: "queue",
        metadata: { [GENERATION_KEY]: goal.generation },
      })
      continuationGenerations.set(item.id, goal.generation)
    }

    async function pause(sessionID: string, goal: Goal) {
      await writeGoal(sessionID, { ...goal, status: "paused", generation: await nextGeneration(sessionID) })
      if ((await readManaged())?.sessionID === sessionID) await changeManagedGoal(sessionID, false)
    }

    function reportPauseFailure(sessionID: string, cause: unknown) {
      console.error(`[cafleet goal] pausing session ${sessionID} failed:`, cause)
    }

    async function recoverActivation(sessionID: string, generation: number) {
      let status: string
      try {
        let persisted = await readGoal(sessionID)
        if (persisted?.status === "active" && persisted.generation === generation) {
          await pause(sessionID, persisted).catch((error) => reportPauseFailure(sessionID, error))
          persisted = await readGoal(sessionID)
        }
        status = JSON.stringify(persisted ?? null)
      } catch (error) {
        console.error(`[cafleet goal] reading persisted status for session ${sessionID} failed:`, error)
        status = "unknown"
      }
      console.error(`[cafleet goal] persisted status for session ${sessionID}: ${status}`)
    }

    async function authorize(tool: string, input: DirectorInput, context: ToolContext) {
      await ctx.permission.assert({
        sessionID: context.sessionID,
        agent: context.agent,
        source: { type: "tool", messageID: context.messageID, id: context.id },
        action: "cafleet",
        resources: [tool],
      } as never)
      return directorRefusal(input)
    }

    async function confirmWake(sessionID: string, goal: Goal, input: GoalToolInput) {
      const managed = await readManaged()
      const current = managed?.sessionID === sessionID ? managed : undefined
      const pending = current?.pending
      if (!current || !pending) {
        if (current?.admitting) return "Wait for the synthetic CAFleet wake in the current context."
        if (input.wake_receipt !== undefined) return "The receipt does not match a pending CAFleet wake."
        return
      }
      if (input.wake_receipt === undefined) {
        return "Wait for the synthetic CAFleet wake in the current context and use its wake_receipt."
      }
      const attached = attachedWakes.get(sessionID)?.wake
      if (pending.receipt !== input.wake_receipt || attached?.inboxID !== pending.inboxID ||
          attached.goalGeneration !== goal.generation || goal.status !== "active" ||
          pending.delivery.goal_generation !== current.generation) {
        return "The receipt does not match the current attached CAFleet wake."
      }
      if (!wakeDatabase || input.database_url !== wakeDatabase) {
        return "Select the database_url supplied in the synthetic CAFleet wake."
      }
      const { data: status, provenance } = await managedWakeResponse<WakeStatus>(
        wakeDatabase, "wake-status", { delivery: pending.delivery }, true,
      )
      if (provenance?.member_id !== input.director_id || provenance.run_id !== null || provenance.operator !== false) {
        return "Select the Director bound to the managed CAFleet wake."
      }
      if (!canConsumeWake(status, pending.delivery) || attachedWakes.get(sessionID)?.wake !== attached) {
        return "The current CAFleet wake is no longer eligible for confirmation."
      }
      if (!await acknowledgeWake(wakeDatabase, current, pending)) {
        return "The current CAFleet wake is no longer eligible for confirmation."
      }
    }

    await ctx.tool.transform((editor) => {
      function addGoalTool(
        name: string,
        description: string,
        update?: (goal: Goal, sessionID: string) => Goal | Promise<Goal>,
      ) {
        editor.add({
          name,
          description,
          input: {
            type: "object",
            properties: update && wakeDatabase && managedKey ? {
              ...directorProperties,
              wake_receipt: { type: "string", description: "The receipt from the current synthetic CAFleet wake." },
            } : directorProperties,
            required: ["director_id"],
            additionalProperties: false,
          },
          execute: async (input, context) => {
            const request = input as GoalToolInput
            const refusal = await authorize(name, request, context)
            if (refusal !== undefined) return result({ ok: false, error: refusal })
            const { sessionID } = context
            return serializeGoal(sessionID, async () => {
              const goal = await readGoal(sessionID)
              if (!update) {
                await touch(sessionID)
                return result(goal ?? null)
              }
              if (!goal) return result({ ok: false, error: "no CAFleet goal is set for this session" })
              const wakeRefusal = await confirmWake(sessionID, goal, request)
              if (wakeRefusal !== undefined) return result({ ok: false, error: wakeRefusal })
              await touch(sessionID)
              const next = await update(goal, sessionID)
              await writeGoal(sessionID, next)
              if (next.status === "complete" && (await readManaged())?.sessionID === sessionID) {
                await changeManagedGoal(sessionID, false)
              }
              awaitingProgress.delete(sessionID)
              return result({ ok: true })
            })
          },
        })
      }

      addGoalTool("cafleet_goal_status", "Report the CAFleet goal of this session.")
      addGoalTool(
        "cafleet_goal_progress",
        "Report a completed step toward the active CAFleet goal of this session.",
        (goal) => ({ ...goal, idle_streak: 0 }),
      )
      addGoalTool(
        "cafleet_goal_complete",
        "Mark the active CAFleet goal of this session as achieved.",
        async (goal, sessionID) => ({
          ...goal,
          status: "complete",
          generation: await nextGeneration(sessionID),
        }),
      )
    })

    await ctx.command.transform((editor) => {
      editor.add({
        name: "cafleet-goal",
        description: "Set a CAFleet goal (text), or report status / pause / resume / clear it.",
        execute: async ({ sessionID, prompt }) => {
          return serializeGoal(sessionID, async () => {
            await touch(sessionID)
            const argument = (prompt.text ?? "").trim()
            const goal = await readGoal(sessionID)
            if (argument === "status" || argument === "") {
              await notice(sessionID, `status: ${JSON.stringify(goal ?? null)}`, true)
              return
            }
            if (["pause", "resume", "clear"].includes(argument) && !goal) {
              throw new Error("no CAFleet goal is set for this session")
            }
            if (argument === "pause") return pause(sessionID, goal!)
            if (argument === "clear") return clearGoal(sessionID)
            const active: Goal = {
              ...(argument === "resume" ? goal! : { objective: argument }),
              status: "active",
              generation: await nextGeneration(sessionID),
              continuations: 0,
              idle_streak: 0,
            }
            try {
              if (await changeManagedGoal(sessionID, true, argument !== "resume")) {
                await writeGoal(sessionID, active)
                await pollManaged(sessionID)
              } else {
                await queueContinuation(sessionID, active)
              }
            } catch (error) {
              await recoverActivation(sessionID, active.generation)
              throw error
            }
          })
        },
      })
    })

    await ctx.session.hook("context", async (input) => {
      const latestUser = lookupExecutable && input.messages.at(-1)
      const attachment: { wake?: WakeAttachment } = {}
      const candidate: { wake?: WakeAttachment } = {}
      attachedWakes.set(input.sessionID, attachment)
      const goal = await readGoal(input.sessionID)
      const managed = await readManaged()
      const pending = managed?.sessionID === input.sessionID ? managed.pending : undefined
      const lastAssistant = input.messages.findLastIndex((message) => message.role === "assistant")
      input.messages = input.messages.filter((message, index) => {
        if (index < lastAssistant || message.role !== "user") return true
        const continuation = message.content.some(
          (part) => part.type === "text" && part.text.startsWith(CONTINUE_PREFIX),
        )
        if (!continuation) return true
        if (goal?.status !== "active") return false
        const generation =
          (message.id === undefined ? undefined : continuationGenerations.get(message.id)) ??
          (message.metadata?.[GENERATION_KEY] as number | undefined)
        const wake = message.metadata?.[WAKE_KEY] as WakeDelivery | undefined
        if (wake) {
          if (
            !pending || !wakeDatabase || message.id !== pending.inboxID ||
            generation !== goal.generation || wake.wake_id !== pending.delivery.wake_id ||
            wake.goal_generation !== pending.delivery.goal_generation || wake.goal_generation !== managed?.generation
          ) return false
          candidate.wake = { inboxID: pending.inboxID, goalGeneration: goal.generation }
        }
        return generation === undefined || generation === goal.generation
      })
      if (wakeDatabase && pending && candidate.wake) {
        try {
          const status = await managedWake<WakeStatus>(wakeDatabase, "wake-status", { delivery: pending.delivery })
          if (canConsumeWake(status, pending.delivery) && attachedWakes.get(input.sessionID) === attachment) {
            attachment.wake = candidate.wake
          }
        } catch (error) {
          wakeDiagnostic(input.sessionID, `cannot verify the queued wake: ${(error as Error).message}`)
        }
        if (!attachment.wake) input.messages = input.messages.filter((message) => message.id !== pending.inboxID)
      }
      if (!attachment.wake && attachedWakes.get(input.sessionID) === attachment) attachedWakes.delete(input.sessionID)

      if (!lookupExecutable || !latestUser || latestUser.role !== "user" || !input.sessionID || !latestUser.id || latestUser.content.length !== 1) return
      const [part] = latestUser.content
      if (part.type !== "text" || !FETCH_PROMPT.test(part.text)) return
      const context = await lookupContext(lookupExecutable, part.text, input.sessionID, latestUser.id).catch(() => undefined)
      if (context !== undefined) latestUser.content = [...latestUser.content, { type: "text", text: context }]
    })

    const events = ctx.event.subscribe({
      types: ["session.inbox.delivered", "session.execution.succeeded", "session.execution.interrupted"],
    })
    async function handleEvent(type: string, data: EventData) {
      await touch(data.sessionID)
      if (type === "session.inbox.delivered") {
        if (data.inboxID !== undefined && continuationGenerations.has(data.inboxID)) {
          awaitingProgress.add(data.sessionID)
        }
        return
      }
      const withoutProgress = awaitingProgress.delete(data.sessionID)
      const goal = await readGoal(data.sessionID)
      if (type === "session.execution.interrupted") {
        attachedWakes.delete(data.sessionID)
        if (data.reason === "user" && goal?.status === "active") await pause(data.sessionID, goal)
        return
      }
      const managed = await readManaged()
      if (wakeDatabase && managed?.sessionID === data.sessionID) {
        const attached = attachedWakes.get(data.sessionID)?.wake
        attachedWakes.delete(data.sessionID)
        const completed = data.inboxID ?? data.messageID
        const pending = managed.pending
        if (pending && attached?.inboxID === pending.inboxID && completed === attached.inboxID &&
            goal?.status === "active" && attached.goalGeneration === goal.generation &&
            pending.delivery.goal_generation === managed.generation) {
          const status = await managedWake<WakeStatus>(wakeDatabase, "wake-status", { delivery: pending.delivery })
          if (canConsumeWake(status, pending.delivery)) await acknowledgeWake(wakeDatabase, managed, pending)
        }
        if (await pollManaged(data.sessionID)) return
      }
      if (goal?.status !== "active") return
      if (wakeDatabase && !managed && await changeManagedGoal(data.sessionID, true)) {
        await pollManaged(data.sessionID)
        return
      }
      const idle = withoutProgress ? goal.idle_streak + 1 : goal.idle_streak
      if (idle >= IDLE_LIMIT) {
        await pause(data.sessionID, { ...goal, idle_streak: idle })
        await notice(
          data.sessionID,
          `paused: no progress in ${IDLE_LIMIT} consecutive continuation turns; ` +
            "the operator resumes it with /cafleet-goal resume",
          false,
        )
        return
      }
      if (goal.continuations >= CONTINUATION_LIMIT) {
        await pause(data.sessionID, { ...goal, idle_streak: idle })
        await notice(
          data.sessionID,
          `paused: reached ${CONTINUATION_LIMIT} continuations; the operator resumes it with /cafleet-goal resume`,
          false,
        )
        return
      }
      await queueContinuation(data.sessionID, { ...goal, idle_streak: idle })
    }

    async function pauseAfterFailure(sessionID: string, cause: unknown) {
      const goal = await readGoal(sessionID)
      if (goal?.status !== "active") return
      await pause(sessionID, goal)
      await notice(
        sessionID,
        `paused: the goal cannot continue (${(cause as Error).message}); ` +
          "the operator resumes it with /cafleet-goal resume",
        false,
      )
    }

    void (async () => {
      for await (const event of events) {
        const { type, data } = event as unknown as { type: string; data: EventData }
        await serializeGoal(data.sessionID, async () => {
          try {
            await handleEvent(type, data)
          } catch (error) {
            console.error(`[cafleet goal] ${type} for session ${data.sessionID} failed:`, error)
            await pauseAfterFailure(data.sessionID, error).catch((pauseError) =>
              reportPauseFailure(data.sessionID, pauseError),
            )
          }
        })
      }
    })()

    if (wakeSignal && wakeDatabase) {
      let reconciling = false
      async function reconcileSignal() {
        const managed = await readManaged()
        if (managed) await serializeGoal(managed.sessionID, () => pollManaged(managed.sessionID))
      }
      const reconcile = () => {
        if (reconciling) return
        reconciling = true
        void reconcileSignal()
          .catch((error) => console.error("[cafleet wake] reconciliation failed:", error))
          .finally(() => { reconciling = false })
      }
      try {
        const watcher = watch(wakeSignal, { persistent: false }, reconcile)
        watcher.on("error", (error) => console.error("[cafleet wake] signal watcher failed:", error))
      } catch (error) {
        console.error("[cafleet wake] signal watcher failed:", error)
      }
      setInterval(reconcile, 5_000).unref()
      reconcile()
    }
  },
})
