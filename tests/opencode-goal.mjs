import assert from "node:assert/strict"
import { registerHooks } from "node:module"
import test from "node:test"
import { pathToFileURL } from "node:url"

registerHooks({
  resolve(specifier, context, next) {
    if (specifier === "@opencode/plugin") {
      return { url: "data:text/javascript,export const Plugin={define:plugin=>plugin}", shortCircuit: true }
    }
    return next(specifier, context)
  },
})
const { default: plugin } = await import(pathToFileURL(process.argv[2]).href)

async function host(storage = new Map()) {
  const sessionID = "goal-session"
  const goalKey = `goal/${sessionID}`
  const entries = new Map()
  const items = []
  const faults = {}
  let command, contextHook

  function inject(key) {
    if (Object.hasOwn(faults, key)) {
      const error = faults[key]
      delete faults[key]
      throw error
    }
  }

  await plugin.setup({
    command: { transform: install => install({ add: value => { command = value } }) },
    tool: { transform: install => install({ add() {} }) },
    storage: {
      get(key) {
        if (key === goalKey) inject("read")
        return storage.get(key)
      },
      set(key, value) {
        if (key === goalKey && value.status === "paused") inject("pause")
        storage.set(key, structuredClone(value))
      },
      remove: key => storage.delete(key),
    },
    session: {
      instructions: { entry: {
        put({ key, value }) {
          inject("put")
          entries.set(key, value)
        },
        remove: ({ key }) => entries.delete(key),
      } },
      synthetic(input) {
        inject("before")
        const item = { ...input, id: String(items.length + 1) }
        items.push(item)
        inject("after")
        return item
      },
      hook(name, handle) {
        assert.equal(name, "context")
        contextHook = handle
      },
    },
    event: { subscribe: () => (async function* () {})() },
  })

  return {
    storage, entries, items, faults,
    command: text => command.execute({ sessionID, prompt: { text } }),
    goal: () => storage.get(goalKey),
    async inContext(item) {
      const message = { id: item.id, metadata: item.metadata, role: "user", content: [{ type: "text", text: item.text }] }
      const input = { sessionID, messages: [message] }
      await contextHook(input)
      return input.messages.length
    },
  }
}

for (const operation of ["set", "resume"]) {
  for (const fault of ["before", "after"]) {
    test(`${operation} pauses on queue failure ${fault} acceptance and can resume`, async () => {
      const h = await host()
      if (operation === "resume") {
        await h.command("original objective")
        await h.command("pause")
      }
      const priorCount = h.items.length
      const primary = Error("queue acknowledgement failed")
      h.faults[fault] = primary
      await assert.rejects(h.command(operation === "set" ? "original objective" : "resume"), error => error === primary)
      const paused = h.goal()
      assert.equal(paused.status, "paused")
      assert.equal(paused.objective, "original objective")
      assert.equal(paused.continuations, 1)
      assert.equal(h.entries.size, 1)
      assert.match(h.entries.get("cafleet-goal"), /paused.*original objective/)
      assert.equal(h.items.length, priorCount + Number(fault === "after"))
      const stale = fault === "after" ? h.items.at(-1) : undefined
      if (stale) {
        assert.ok(paused.generation > stale.metadata.cafleetGoalGeneration)
        assert.equal(await h.inContext(stale), 0)
      }
      await h.command("resume")
      const recovered = h.goal()
      assert.equal(recovered.status, "active")
      assert.ok(recovered.generation > paused.generation)
      assert.equal(recovered.continuations, 1)
      assert.equal(recovered.idle_streak, 0)
      assert.equal(h.items.length, priorCount + Number(fault === "after") + 1)
      const current = h.items.at(-1)
      assert.equal(current.metadata.cafleetGoalGeneration, recovered.generation)
      assert.equal(await h.inContext(current), 1)
      if (stale) assert.equal(await h.inContext(stale), 0)
    })
  }
}

test("a failed pause reports the storage failure and propagates the queue failure", async t => {
  const h = await host()
  const primary = Error("queue rejected")
  const secondary = Error("pause write failed")
  const diagnostic = t.mock.method(console, "error", () => {})
  h.faults.before = primary
  h.faults.pause = secondary
  await assert.rejects(h.command("objective"), error => error === primary)
  assert.ok(diagnostic.mock.calls.some(call => call.arguments.some(value => String(value).includes(secondary.message))))
  await h.command("status")
  assert.match(h.items.at(-1).text, /"status":"active"/)
  assert.equal(h.goal().continuations, 1)
})

for (const fault of ["read", "put"]) {
  test(`first touch retries a failed ${fault} on the next command`, async () => {
    const original = await host()
    await original.command("restore this goal")
    const restored = await host(original.storage)
    const error = Error(`first ${fault} failed`)
    restored.faults[fault] = error
    await assert.rejects(restored.command("status"), observed => observed === error)
    assert.equal(restored.entries.size, 0)
    await restored.command("status")
    assert.deepEqual([...restored.entries], [...original.entries])
    assert.equal(restored.goal().continuations, 1)
    restored.faults.put = Error("unexpected second restoration")
    await restored.command("status")
  })
}

for (const status of ["absent", "paused"]) {
  test(`first touch leaves a ${status} goal without an active instruction`, async () => {
    const original = await host()
    if (status === "paused") {
      await original.command("objective")
      await original.command("pause")
    }
    const restored = await host(original.storage)
    await restored.command("status")
    assert.equal(restored.entries.size, 0)
    assert.deepEqual(restored.items.map(item => item.text), [
      `[cafleet goal] status: ${JSON.stringify(original.goal() ?? null)}`,
    ])
  })
}
