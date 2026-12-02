import { Plugin } from "@opencode/plugin"
import { execFile } from "node:child_process"
import { accessSync, constants, readFileSync, statSync } from "node:fs"
import { fileURLToPath } from "node:url"

const GOAL_PREFIX = "[cafleet goal] "
const CONTINUE_PREFIX = `${GOAL_PREFIX}Continue working toward the active goal: `
const MEMBER_REFUSAL = "cafleet tools run only in a Director session"
const SETUP_FIX = "run 'cafleet setup --coding-agent opencode'"
const ENTRY_KEY = "cafleet-goal"
const GENERATION_KEY = "cafleetGoalGeneration"
const IDLE_LIMIT = 3
const CONTINUATION_LIMIT = 50
const VERIFY_TIMEOUT_MS = 10_000

type Status = "active" | "paused" | "complete"

interface Goal {
  objective: string
  status: Status
  generation: number
  continuations: number
  idle_streak: number
}

interface TurnState {
  continuationTurn: boolean
  progressed: boolean
}

interface EventData {
  sessionID: string
  inboxID?: string
  reason?: string
}

interface DirectorInput {
  director_id: number
  database_url?: string
}

interface ToolContext {
  readonly sessionID: string
  readonly agent: string
  readonly messageID: string
  readonly id: string
}

const result = (fields: Record<string, unknown>) => ({ content: JSON.stringify(fields) })

function recordedExecutable(): string {
  const record = fileURLToPath(new URL("./cafleet.executable", import.meta.url))
  let target: string
  try {
    target = readFileSync(record, "utf8").trim()
  } catch (error) {
    throw new Error(`executable record ${record}: ${(error as Error).message}; ${SETUP_FIX}`)
  }
  try {
    if (!statSync(target).isFile()) throw new Error(`${target} is not a file`)
    accessSync(target, constants.X_OK)
  } catch (error) {
    throw new Error(`executable record ${record}: ${(error as Error).message}; ${SETUP_FIX}`)
  }
  return target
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
    const turns = new Map<string, TurnState>()
    const touched = new Set<string>()
    const goalChains = new Map<string, Promise<unknown>>()

    function serializeGoal<T>(sessionID: string, operation: () => Promise<T>): Promise<T> {
      const run = (goalChains.get(sessionID) ?? Promise.resolve()).then(operation)
      goalChains.set(sessionID, run.catch(() => undefined))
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

    async function queueContinuation(sessionID: string, goal: Goal, source: "command" | "event") {
      const next = { ...goal, continuations: goal.continuations + 1 }
      await writeGoal(sessionID, next)
      try {
        const item = await ctx.session.synthetic({
          sessionID,
          text:
            `${CONTINUE_PREFIX}${goal.objective}. ` +
            "Call cafleet_goal_progress after each step and cafleet_goal_complete when it is achieved.",
          delivery: "queue",
          metadata: { [GENERATION_KEY]: goal.generation },
        })
        continuationGenerations.set(item.id, goal.generation)
      } catch (cause) {
        if (source === "command") {
          await pause(sessionID, next).catch((pauseError) => reportPauseFailure(sessionID, pauseError))
        }
        throw cause
      }
    }

    async function pause(sessionID: string, goal: Goal) {
      await writeGoal(sessionID, { ...goal, status: "paused", generation: await nextGeneration(sessionID) })
    }

    function reportPauseFailure(sessionID: string, cause: unknown) {
      console.error(`[cafleet goal] pausing session ${sessionID} failed:`, cause)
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

    await ctx.tool.transform((editor) => {
      editor.add({
        name: "cafleet_goal_status",
        description: "Report the CAFleet goal of this session.",
        input: {
          type: "object",
          properties: directorProperties,
          required: ["director_id"],
          additionalProperties: false,
        },
        execute: async (input, context) => {
          const refusal = await authorize("cafleet_goal_status", input as DirectorInput, context)
          if (refusal !== undefined) return result({ ok: false, error: refusal })
          return serializeGoal(context.sessionID, async () => {
            await touch(context.sessionID)
            return { content: JSON.stringify((await readGoal(context.sessionID)) ?? null) }
          })
        },
      })
      editor.add({
        name: "cafleet_goal_progress",
        description: "Report a completed step toward the active CAFleet goal of this session.",
        input: {
          type: "object",
          properties: { ...directorProperties, note: { type: "string" } },
          required: ["director_id", "note"],
          additionalProperties: false,
        },
        execute: async (input, context) => {
          const refusal = await authorize("cafleet_goal_progress", input as DirectorInput, context)
          if (refusal !== undefined) return result({ ok: false, error: refusal })
          return serializeGoal(context.sessionID, async () => {
            await touch(context.sessionID)
            const goal = await readGoal(context.sessionID)
            if (!goal) return result({ ok: false, error: "no CAFleet goal is set for this session" })
            await writeGoal(context.sessionID, { ...goal, idle_streak: 0 })
            turns.set(context.sessionID, { ...(turns.get(context.sessionID) ?? { continuationTurn: false }), progressed: true })
            return result({ ok: true })
          })
        },
      })
      editor.add({
        name: "cafleet_goal_complete",
        description: "Mark the active CAFleet goal of this session as achieved.",
        input: {
          type: "object",
          properties: { ...directorProperties, summary: { type: "string" } },
          required: ["director_id", "summary"],
          additionalProperties: false,
        },
        execute: async (input, context) => {
          const refusal = await authorize("cafleet_goal_complete", input as DirectorInput, context)
          if (refusal !== undefined) return result({ ok: false, error: refusal })
          return serializeGoal(context.sessionID, async () => {
            await touch(context.sessionID)
            const goal = await readGoal(context.sessionID)
            if (!goal) return result({ ok: false, error: "no CAFleet goal is set for this session" })
            await writeGoal(context.sessionID, {
              ...goal,
              status: "complete",
              generation: await nextGeneration(context.sessionID),
            })
            turns.set(context.sessionID, { ...(turns.get(context.sessionID) ?? { continuationTurn: false }), progressed: true })
            return result({ ok: true })
          })
        },
      })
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
            if (argument === "resume") {
              const resumed: Goal = {
                ...goal!,
                status: "active",
                generation: await nextGeneration(sessionID),
                continuations: 0,
                idle_streak: 0,
              }
              return queueContinuation(sessionID, resumed, "command")
            }
            const created: Goal = {
              objective: argument,
              status: "active",
              generation: await nextGeneration(sessionID),
              continuations: 0,
              idle_streak: 0,
            }
            return queueContinuation(sessionID, created, "command")
          })
        },
      })
    })

    await ctx.session.hook("context", async (input) => {
      const goal = await readGoal(input.sessionID)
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
        return generation === undefined || generation === goal.generation
      })
    })

    const events = ctx.event.subscribe({
      types: ["session.inbox.delivered", "session.execution.succeeded", "session.execution.interrupted"],
    })
    async function handleEvent(type: string, data: EventData) {
      await touch(data.sessionID)
      if (type === "session.inbox.delivered") {
        if (data.inboxID !== undefined && continuationGenerations.has(data.inboxID)) {
          turns.set(data.sessionID, { continuationTurn: true, progressed: false })
        }
        return
      }
      const turn = turns.get(data.sessionID)
      turns.delete(data.sessionID)
      const goal = await readGoal(data.sessionID)
      if (goal?.status !== "active") return
      if (type === "session.execution.interrupted") {
        if (data.reason === "user") await pause(data.sessionID, goal)
        return
      }
      const idle = turn?.continuationTurn && !turn.progressed ? goal.idle_streak + 1 : goal.idle_streak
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
      await queueContinuation(data.sessionID, { ...goal, idle_streak: idle }, "event")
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
  },
})
