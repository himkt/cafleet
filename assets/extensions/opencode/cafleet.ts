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

interface EventData {
  sessionID: string
  inboxID?: string
  reason?: string
}

const LOOKUP_TIMEOUT_MS = 2_000
const FETCH_PROMPT = /^\[cafleet #[1-9][0-9]* from #[1-9][0-9]*\] resume your work if something was running \| fetch(?![\s\S])/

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

    function serializeGoal<T>(sessionID: string, operation: () => Promise<T>): Promise<T> {
      const run = (goalChains.get(sessionID) ?? Promise.resolve()).then(operation)
      function release() {
        if (goalChains.get(sessionID) === tail) goalChains.delete(sessionID)
      }
      const tail = run.then(release, release)
      goalChains.set(sessionID, tail)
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
            properties: directorProperties,
            required: ["director_id"],
            additionalProperties: false,
          },
          execute: async (input, context) => {
            const refusal = await authorize(name, input as DirectorInput, context)
            if (refusal !== undefined) return result({ ok: false, error: refusal })
            const { sessionID } = context
            return serializeGoal(sessionID, async () => {
              await touch(sessionID)
              const goal = await readGoal(sessionID)
              if (!update) return result(goal ?? null)
              if (!goal) return result({ ok: false, error: "no CAFleet goal is set for this session" })
              await writeGoal(sessionID, await update(goal, sessionID))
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
              await queueContinuation(sessionID, active)
            } catch (error) {
              await recoverActivation(sessionID, active.generation)
              throw error
            }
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
      const lookupExecutable = process.env.CAFLEET_LOOKUP_EXE
      const latestUser = input.messages.at(-1)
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
      if (goal?.status !== "active") return
      if (type === "session.execution.interrupted") {
        if (data.reason === "user") await pause(data.sessionID, goal)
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
  },
})
