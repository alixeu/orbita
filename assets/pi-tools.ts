import * as fs from "node:fs";
import * as path from "node:path";
import { createHash } from "node:crypto";
import { DatabaseSync } from "node:sqlite";
import { StringEnum } from "@earendil-works/pi-ai";
import { createCodemodeExtension, createReadToolDefinition,
  type AgentToolResult, type ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { Type, type TSchema } from "typebox";

type ToolSchema = { name: string; description: string; parameters: TSchema };

interface LoopContext {
  token: string;
  role_event?: { id: string; phase: string; kind: string };
  operations?: ToolSchema[];
  agent_chat?: boolean;
  chat_role_prompt?: string;
  agent_workflow?: boolean;
  workflow_tools?: ToolSchema[];
  role_active_tools?: string[];
  root: string;
  inputs?: Array<{ path: string; file: string; sha256: string }>;
  candidate_checkout?: { cwd: string };
  staging_revision?: string;
  evidence: Array<{ id: number; kind?: string; data?: { path?: string } }>;
  evidence_db?: string;
  disable_evidence_tools?: boolean;
  task_id?: string;
  web_research?: boolean;
  web_request_limit: number;
  github_editor?: boolean;
  live_probe_check?: boolean;
  max_tool_calls?: number;
  todo_list_enabled?: boolean;
}

type Todo = { text: string; status: "pending" | "in_progress" | "completed" };
type PlanReceipt = { error: string } | { token: string; todos: Todo[] };

function reply(text: string) {
  return { content: [{ type: "text" as const, text }], details: {} };
}

// Keep machine receipts in details. The model sees readable reference
// material, including the original Markdown of documents and code excerpts.
function material(value: unknown): string {
  if (value === null || value === undefined) return "";
  if (Array.isArray(value)) return value.map((item) => "- " + material(item)).join("\n");
  if (typeof value !== "object") return String(value);
  const labels: Record<string, string> = {
    id: "ID", kind: "Kind", data: "Data", summary: "Summary", title: "Title", notes: "Notes",
    text: "Text", path: "Path", line: "Line", matches: "Matches", next: "Next", revision: "Revision",
    untrusted_excerpt: "Excerpt", created_at: "Recorded at", result: "Result", role: "Role", question: "Question",
  };
  return Object.entries(value).flatMap(([key, item]) => {
    if (item == null || ["token", "session_file", "manager_session_file", "thinkingSignature"].includes(key)) return [];
    const text = material(item);
    return text ? [(labels[key] ?? key) + (text.includes("\n") ? "\n" : "　") + text] : [];
  }).join("\n");
}

function evidencePage(value: unknown, start: number) {
  const rendered = material(value);
  if (!Number.isSafeInteger(start) || start < 0 || start >= rendered.length || /[\uDC00-\uDFFF]/.test(rendered[start])) {
    throw new Error("Use a valid offset within the material range or continue from the previous next_offset.");
  }
  let end = Math.min(start + 20_000, rendered.length);
  if (end < rendered.length && /[\uD800-\uDBFF]/.test(rendered[end - 1])) end--;
  const next_offset = end < rendered.length ? end : null;
  const heading = next_offset === null ? "Reference material (last page)" : "Reference material, next_offset = " + next_offset;
  return {
    content: [...reply(heading + "\n").content, ...reply(rendered.slice(start, end)).content],
    details: { next_offset, total: rendered.length },
  };
}

function queryEvidence<T>(file: string, query: (db: DatabaseSync) => T): T {
  const db = new DatabaseSync(file, { readOnly: true });
  try {
    return query(db);
  } finally {
    db.close();
  }
}

// message_end handlers run before session persistence; turn_end has the completed assistant and tool results.
function registerContextUsage(pi: ExtensionAPI, context: LoopContext) {
  if (context.agent_workflow !== true) return;
  pi.on("turn_end", async ({ message }, ctx) => {
    if (message.role !== "assistant") return;
    const usage = ctx.getContextUsage();
    if (usage === undefined) return;
    await ctx.ui.input("orbita:context_usage:" + context.token, JSON.stringify(usage));
  });
}

// Pi forwards raw provider events separately from the assistant's Markdown.
// Only the provider's completed search and structured citations are evidence.
function registerNativeSearch(pi: ExtensionAPI, context: LoopContext) {
  let remaining = context.web_request_limit;
  let active = false;
  // Providers may cite several searches together in the final message.
  const newResponse = () => ({
    count: 0, failed: 0, lastCompleted: false, citations: new Map<string, string>(),
  });
  let response = newResponse();
  pi.on("before_provider_request", async (event, ctx) => {
    active = false;
    if (context.web_request_limit && !remaining) return;
    const api = ctx.model?.api;
    if (api !== "openai-responses" && api !== "openai-codex-responses") {
      const error = "This model API does not support native web search. Configure a Responses model supporting web_search.";
      await ctx.ui.input("orbita:citations:" + context.token, JSON.stringify({ error }));
      return;
    }
    const payload = event.payload as { tools?: { type: string }[] };
    if (remaining) remaining--;
    active = true;
    response = newResponse();
    return { ...payload, tools: [...(payload.tools ?? []), { type: "web_search" }] };
  });

  pi.on("provider_stream_event", async (event, ctx) => {
    if (!active) return;
    const data = event.data as {
      type: string;
      response?: { status?: string };
      item?: {
        type: string;
        status?: string;
        content?: { annotations?: { type: string; url?: string; title?: string }[] }[];
      };
    };
    if (data.type === "response.created") response = newResponse();
    if (data.type === "response.output_item.done") {
      const item = data.item;
      if (item?.type === "web_search_call") {
        response.count++;
        response.lastCompleted = item.status === "completed";
        if (!response.lastCompleted) response.failed++;
      }
      // An annotation following a failed search cannot be attributed to an earlier success.
      if (response.lastCompleted && item?.type === "message" && (item.status === undefined || item.status === "completed")) {
        for (const part of item.content ?? []) for (const annotation of part.annotations ?? []) {
          if (annotation.type === "url_citation" && typeof annotation.url === "string") {
            response.citations.set(annotation.url, annotation.title ?? "");
          }
        }
      }
    }
    const completed = data.type === "response.completed" && (!data.response?.status || data.response.status === "completed");
    if (!["response.completed", "response.failed", "response.incomplete", "error"].includes(data.type)) return;
    active = false;
    const route = "orbita:citations:" + context.token;
    const sources = completed
      ? Array.from(response.citations, ([url, title]) => ({ url, title }))
      : [];
    const error = !completed
      ? "Web search response did not finish. Sources could not be verified."
      : response.failed ? "One or more native web searches did not finish." : undefined;
    await ctx.ui.input(route, JSON.stringify({
      searched: completed && response.count > response.failed,
      search_count: response.count,
      failed_search_count: response.failed || undefined,
      sources, error,
    }));
  });
}

// Do not turn obsolete schemas from a restored session into generic staged writes.
const retiredTools = new Set(["tool_search", "submit_result", "correct_submission", "web_research", "enable_web_search", "send_message", "manage_task"]);

function delegationError(args: Record<string, unknown>, chatSchema?: { properties?: { role?: { enum: string[] } } }) {
  const fields = ["task", "title", "mode", "references", "role"];
  if (chatSchema && "role" in args &&
      (typeof args.role !== "string" || !chatSchema.properties?.role?.enum?.includes(args.role))) {
    return "Choose a role from the current chat team or omit role for a general assistant.";
  }
  if (Object.keys(args).some(key => !fields.includes(key))) return "Use references to locate material for a fresh session.";
  if (args.mode !== undefined && args.mode !== "wait" && args.mode !== "async" &&
      !(chatSchema && args.mode === "yield")) return chatSchema ? "Expected mode async, wait or yield." : "Expected mode async or wait.";
}

function registerWorkflowTools(pi: ExtensionAPI, context: LoopContext) {
  const registered = new Set<string>();
  const chat = context.agent_chat === true;
  if (!chat && context.agent_workflow !== true) return registered;
  // Pi admits parallel siblings before execution. Close only new admissions,
  // including nested calls, as soon as the host confirms a chat yield.
  let chatYielded = false;
  if (chat) {
    pi.on("message_end", ({ message }) => {
      if (message.role === "assistant") chatYielded = false;
    });
    pi.on("tool_call", () => {
      if (chatYielded) return { block: true, reason: "The host accepted a chat yield. Resume next turn." };
    });
  }
  for (const { name, description, parameters } of context.workflow_tools ?? []) {
    // Workflow delegation and plans still need their authenticated scheduler receipts.
    if (!chat && (name === "delegate_task" || name === "update_plan")) continue;
    if (registered.has(name) || retiredTools.has(name)) continue;
    registered.add(name);
    pi.registerTool({
      name, label: name, description, promptSnippet: description.split(/(?<=\.)\s+|\n/, 1)[0],
      parameters: Type.Unsafe<Record<string, unknown>>(parameters),
      executionMode: ["update_plan", "request_decision", "delegate_task", "thread_send", "task_cancel"].includes(name)
        ? "sequential" : undefined,
      async execute(call_id, args, signal, _update, ctx) {
        // Never stage an operation here. The RPC reply is the live result, and
        // replaying it as an operation at settlement would repeat a write.
        const failure = (error: string, result: unknown = { error }) => ({
          ...reply(JSON.stringify(result)), isError: true,
          details: { error, workflow: { name, call_id, result } },
        });
        if (!call_id?.trim()) return failure("Missing Pi tool call ID.");
        if (name === "delegate_task") {
          const error = delegationError(args, parameters);
          if (error) return failure(error);
        }
        if (signal?.aborted) return failure(`${name} interrupted.`);
        const body = JSON.stringify({ name, args, call_id });
        const raw = await ctx.ui.input("orbita:workflow:" + context.token, body, { signal });
        if (!raw) return failure(`${name} interrupted.`);
        let result: Record<string, unknown>;
        try {
          result = JSON.parse(raw);
        } catch {
          return failure(`Invalid JSON reply for ${name}.`);
        }
        if (!result || typeof result !== "object" || Array.isArray(result)) return failure(`Invalid reply for ${name}.`);
        if (result.error != null || result.ok === false) {
          return failure(String(result.error ?? result.message ?? `${name} rejected.`), result);
        }
        if (chat && name === "delegate_task" && args.mode === "yield" && result.should_yield === true) {
          chatYielded = true;
        }
        const waiting = name === "request_decision" && result.waiting === true;
        const terminate = waiting || result.terminate === true || result.should_yield === true;
        return {
          ...reply(raw),
          ...(terminate ? { terminate: true } : {}),
          details: { workflow: { name, call_id, result } },
        };
      },
    });
  }
  return registered;
}

function registerTaskWorkspace(pi: ExtensionAPI, context: LoopContext) {
  const root = fs.realpathSync(context.root);
  const checkout = context.candidate_checkout;
  const cwd = fs.realpathSync(checkout?.cwd ?? root);
  if (cwd !== fs.realpathSync(process.cwd())) throw new Error("Pi started in the wrong checkout.");

  const staged = cwd !== root;
  const revision = context.staging_revision;
  if (revision !== undefined && !/^[1-9][0-9]*$/.test(revision)) throw new Error("Invalid staging revision.");
  const directory = revision === undefined ? "candidate-staging" : `candidate-staging-r${revision}`;
  if (staged && cwd !== path.join(root, ".loopllm", directory)) {
    throw new Error("Invalid staging location.");
  }
  const utf8 = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true });
  const hash = (bytes: Buffer) => createHash("sha256").update(bytes).digest("hex");
  function readPath(file: string) {
    const draft = path.resolve(cwd, file);
    if (!staged || path.isAbsolute(file) || file.startsWith("~/") || file.startsWith("file://") || fs.existsSync(draft)) return draft;
    const baseline = path.resolve(root, file);
    return fs.existsSync(baseline) ? baseline : draft;
  }

  if (staged) {
    const read = createReadToolDefinition(cwd);
    const execute = read.execute;
    read.description += " For relative paths, a staged draft takes precedence over the project file.";
    read.execute = (id, args, signal, update, ctx) => {
      const source = readPath(args.path);
      return execute(id, source === path.resolve(cwd, args.path) ? args : { ...args, path: source }, signal, update, ctx);
    };
    pi.registerTool(read);
  }
  pi.registerTool({
    name: "list_files", label: "List task files",
    promptSnippet: "List a directory. Use measure=true for exact text sizes and line counts.",
    description: "List files and directories at a relative path. Use measure=true for lines, Unicode characters including whitespace, and bytes per UTF-8 file. Never probe beyond EOF to count lines. Up to 8 MB per file and 16 MB per page.",
    parameters: Type.Object({ path: Type.Optional(Type.String()), offset: Type.Optional(Type.Integer({minimum:0})), measure: Type.Optional(Type.Boolean()) }),
    async execute(_id, {path: file = ".", offset = 0, measure = false}) {
      const dir = path.resolve(cwd, file);
      const dirs = staged && !path.isAbsolute(file) ? [dir, path.resolve(root, file)] : [dir];
      const names = Array.from(new Set(dirs.filter(d => fs.existsSync(d)).flatMap(d => fs.readdirSync(d, {withFileTypes:true}))
        .filter(entry => (entry.isFile() || entry.isDirectory()) && !/^\.(?:git|loopllm)$/i.test(entry.name))
        .map(entry => entry.name + (entry.isDirectory() ? "/" : "")))).sort();
      const rows: string[] = [];
      let remaining = 16_000_000;
      for (const name of names.slice(offset, offset + 200)) {
        if (!measure || name.endsWith("/")) { rows.push(name); continue; }
        const relative = file === "." ? name : file + "/" + name;
        try {
          const source = readPath(relative);
          const stat = fs.statSync(source);
          if (!stat.isFile() || stat.size > 8_000_000) throw new Error("File cannot be measured.");
          if (stat.size > remaining) break;
          const bytes = fs.readFileSync(source);
          remaining -= bytes.length;
          const body = utf8.decode(bytes);
          let lines = body && !body.endsWith("\n") ? 1 : 0;
          let chars = 0;
          for (const c of body) { chars++; if (c === "\n") lines++; }
          rows.push(`${name}\t${lines} lines\t${chars} characters\t${bytes.length} bytes`);
        } catch { rows.push(name + "\tunmeasured"); }
      }
      const next = offset + rows.length;
      return reply(rows.join("\n") + (names.length > next ? `\nNext offset ${next}` : ""));
    },
  });

  if (context.inputs?.length) {
    const inputs = context.inputs;
    pi.registerTool({
      name: "read_input", label: "Read approved input",
      promptSnippet: "Read a frozen operator-provided input by its relative source path.",
      description: "Read an explicitly authorized input. Omit path to see available files and digests.",
      parameters: Type.Object({ path: Type.Optional(Type.String()), offset: Type.Optional(Type.Integer({ minimum: 0 })) }),
      async execute(_id, { path: name, offset = 0 }) {
        if (!name) return reply(inputs.map(({path, sha256}) => path + " " + sha256).join("\n"));
        const item = inputs.find(item => item.path === name);
        if (!item) throw new Error("Input not authorized for this task.");
        const data = fs.readFileSync(item.file);
        if (hash(data) !== item.sha256) throw new Error("Input digest mismatch.");
        return evidencePage(data.toString("utf8"), offset);
      },
    });
  }

  if (context.operations?.some((tool) => tool.name === "review_acceptance")) {
    pi.on("tool_result", (event) => {
      // Pi binds both direct and nested read results to validated inputs before this hook.
      if (event.toolName !== "read" || event.isError || event.content.length !== 1) return;
      const block = event.content[0];
      const { path: file, offset = 1, limit = Number.MAX_SAFE_INTEGER } = event.input;
      if (block.type !== "text" || !block.text || typeof file !== "string" ||
          typeof offset !== "number" || !Number.isSafeInteger(offset) || offset < 1 ||
          typeof limit !== "number" || !Number.isSafeInteger(limit) || limit < 1) return;
      const details = event.details as { truncation?: { outputLines: number; firstLineExceedsLimit?: boolean } } | undefined;
      // Native read appends pagination hints. Its head truncation only emits complete lines.
      const cut = details?.truncation;
      const count = cut ? cut.outputLines : Math.min(limit, block.text.replace(/\n$/, "").split("\n").length);
      if (cut?.firstLineExceedsLimit || !Number.isSafeInteger(count) || count < 1) return;
      let relative: string;
      try {
        relative = path.relative(cwd, fs.realpathSync(path.resolve(cwd, file)));
      } catch {
        return;
      }
      if (!relative || relative === ".." || relative.startsWith(".." + path.sep) || path.isAbsolute(relative)) return;
      const source_read = { path: relative.split(path.sep).join("/"), first_line: offset, last_line: offset + count - 1, truncated: false };
      return { details: { ...details, source_read } };
    });
  }
}

function registerCodemode(pi: ExtensionAPI) {
  const scripts = new Map<string, { remaining: number; stop: AbortController; terminate: boolean }>();
  // Pi records attempts before validation. Stop the worker on overflow so a
  // script catching each rejection cannot keep generating nested receipts.
  pi.on("tool_execution_start", ({ parentToolCallId }) => {
    const script = parentToolCallId && scripts.get(parentToolCallId);
    if (script && --script.remaining < 0) script.stop.abort();
  });
  pi.on("tool_call", event => {
    const parent = event.parentToolCallId;
    if (parent === undefined) return;
    const script = scripts.get(parent);
    if (!script || script.stop.signal.aborted || event.toolName === "codemode") {
      return { block: true, reason: "Invalid, recursive or expired codemode call." };
    }
    if (script.terminate) {
      return { block: true, reason: "The host ended this codemode turn." };
    }
  });
  // Pi returns nested results to the script. Forward host yield decisions even
  // when the script ignores a result or returns unrelated text.
  pi.on("tool_execution_end", ({ parentToolCallId, result }) => {
    const script = parentToolCallId && scripts.get(parentToolCallId);
    if (script && result?.terminate === true) script.terminate = true;
  });
  createCodemodeExtension({ models: false, mode: "on", inlineBudget: 0 })({
    ...pi,
    // Discard native store() writes. Never resume scripts from a foreign store.
    appendEntry() {},
    registerTool(tool) {
      pi.registerTool({
        ...tool,
        defaultActive: true,
        promptSnippet: "Chain tools and filter results in sandboxed JavaScript.",
        promptGuidelines: ["Follow references in one codemode call from the first read. Filter independent reads in parallel. Prefer direct calls for short or verbatim output."],
        description: "Async JavaScript body. Use await tools.<name>(args) for session tools. Return needed text only. No direct Node, network or persistence. Budget counts scripts and calls. Max 64 nested calls, 30s, 4096 output tokens.",
        async execute(id, args, signal, _update, ctx) {
          // Pi only propagates truthy parent IDs to tool_call handlers.
          if (!id?.trim() || scripts.has(id)) throw new Error("Missing or duplicate codemode call ID.");
          if (ctx.sessionManager.getBranch().some(entry => entry.type === "custom" && entry.customType === "codemode-store")) {
            throw new Error("Codemode cannot use a recording with stored script data.");
          }
          const code = boundedSource((args as { code: string }).code);
          const stop = new AbortController();
          const script = { remaining: 64, stop, terminate: false };
          scripts.set(id, script);
          let result;
          try {
            const cancellation = signal ? AbortSignal.any([signal, stop.signal]) : stop.signal;
            result = await tool.execute(id, { ...args, code }, cancellation, undefined, ctx);
          } finally {
            scripts.delete(id);
          }
          // Pi applies its token limit only to text, before adding image paths.
          const invalid = result.content.some(item => item.type !== "text") ||
            Buffer.byteLength(JSON.stringify(result.content)) > 65536;
          const rejection = stop.signal.aborted ? "Script failed\nCodemode nested call limit reached." :
            invalid ? "Codemode requires bounded text output." : undefined;
          return {
            ...(rejection ? { ...reply(rejection), isError: true } : result),
            details: {}, // Pi records child IDs and statuses separately in nestedCalls.
            ...(script.terminate ? { terminate: true } : {}),
          };
        },
      });
    },
  });
}

function boundedSource(source: string) {
  const header = /^[^\S\n]*\/\/ @options:([^\n]*)\n/.exec(source);
  const options = header ? JSON.parse(header[1]) : {};
  if (!options || typeof options !== "object" || Array.isArray(options)) throw new Error("Invalid codemode options.");
  for (const [key, limit] of Object.entries({ timeout_ms: 30000, max_output_tokens: 4096 })) {
    if (!(key in options)) options[key] = limit;
    if (!Number.isSafeInteger(options[key]) || options[key] < 1 || options[key] > limit) {
      throw new Error(`Codemode ${key} must be from 1 to ${limit}.`);
    }
  }
  return `// @options: ${JSON.stringify(options)}\n${source.slice(header?.[0].length ?? 0)}`;
}

export default function loopTools(pi: ExtensionAPI) {
  const config = process.env.ORBITA_CONTEXT;
  if (!config) throw new Error("The orbita action context is missing.");
  const context: LoopContext = JSON.parse(fs.readFileSync(config, "utf-8"));
  const workflow = context.agent_workflow === true;
  const nativeSearch = workflow && context.web_research === true;
  if (context.agent_chat === true && workflow) throw new Error("Conflicting chat and workflow scopes.");
  registerCodemode(pi);
  registerContextUsage(pi, context);
  if (context.agent_chat === true && context.chat_role_prompt) {
    pi.on("before_agent_start", event => ({
      systemPrompt: `${event.systemPrompt}\n\n${context.chat_role_prompt}`,
    }));
  }
  // Override any restored loadout for a scoped role. The host has already
  // intersected the role selection with the tools available in this phase.
  if (context.role_active_tools) {
    const allowed = new Set(context.role_active_tools);
    pi.on("session_start", () => { pi.setActiveTools([...allowed]); });
    pi.on("tool_call", ({ toolName }) => {
      if (!allowed.has(toolName)) return { block: true, reason: "Tool unavailable for this role." };
    });
  } else if (context.agent_chat === true) pi.on("session_start", () => {
    const active = pi.getActiveTools();
    if (!active.includes("codemode")) pi.setActiveTools([...active, "codemode"]);
  });
  if (context.task_id && !context.agent_chat && !context.github_editor && !nativeSearch) {
    registerTaskWorkspace(pi, context);
  }

  pi.registerCommand("orbita-protocol", {
    description: "Identify the scoped orbita adapter.",
    handler: async (args) => {
      const event = context.role_event;
      if (!event) return;
      const sep = args.indexOf(" ");
      const id = sep < 0 ? args : args.slice(0, sep);
      const retry = id === event.id + "-retry";
      if (!retry && (id !== event.id || event.kind === "task.opened")) return;
      const kind = retry ? "operation.incomplete" : event.kind;
      const body = sep < 0 ? "" : args.slice(sep + 1);
      pi.sendMessage({
        customType: "pi-loop.event",
        content: [kind, body].filter(Boolean).join("\n"),
        display: true,
        details: { id, kind, phase: event.phase },
      }, { triggerTurn: true });
    },
  });

  // A custom entry stays in the recording, outside the model's message history.
  pi.on("agent_start", (_event, ctx) => {
    const active = new Set(pi.getActiveTools());
    const loaded = pi.getAllTools().filter((tool) => active.has(tool.name));
    const commands = pi.getCommands?.() ?? [];
    const resources = {
      skills: commands.filter((c) => c.source === "skill").map((c) => c.name),
      prompts: commands.filter((c) => c.source === "prompt").map((c) => c.name),
      extensions: [...new Set([...loaded, ...commands.filter((c) => c.source === "extension")]
        .flatMap((item) => item.sourceInfo?.path && !item.sourceInfo.path.startsWith("builtin:") ? [path.basename(item.sourceInfo.path)] : []))],
    };
    const prior = ctx.sessionManager?.getBranch().findLast((entry) =>
      entry.type === "custom" && entry.customType === "pi-loop.context");
    // Pi records tool changes in system messages, including changes during a turn.
    const previous = prior?.type === "custom" ? prior.data as { resources?: unknown } | undefined : undefined;
    if (JSON.stringify(previous?.resources) !== JSON.stringify(resources)) {
      pi.appendEntry("pi-loop.context", { resources });
    }
  });

  let remaining = context.max_tool_calls ?? 0;
  if (remaining > 0) {
    // Pi emits start before validating arguments. Charge even malformed nested
    // calls, while keeping concurrent calls' reservations separate by Pi ID.
    const permits = new Set<string>();
    pi.on("tool_execution_start", ({ toolCallId }) => {
      if (remaining > 0) {
        remaining--;
        permits.add(toolCallId);
      }
    });
    pi.on("tool_execution_end", ({ toolCallId }) => { permits.delete(toolCallId); });
    pi.on("tool_call", ({ toolCallId }) => {
      if (!permits.delete(toolCallId)) {
        return { block: true, reason: "Session tool call limit reached. Explain the available result and remaining gaps." };
      }
    });
  }
  // The host already reserved this public search. Only provider events can supply evidence.
  if (nativeSearch) return registerNativeSearch(pi, context);

  const bridged = registerWorkflowTools(pi, context);
  if (bridged.has("delegate_task") || (workflow && context.operations?.some(op => op.name === "delegate_task"))) {
    // Pi checks every finalized result after tool_execution_end. A host yield
    // (including one inside codemode) can arrive after native siblings finish.
    const siblings: AgentToolResult<unknown>[] = [];
    let yielding = false;
    pi.on("message_end", ({ message }) => {
      if (message.role === "assistant") {
        siblings.length = 0;
        yielding = false;
      }
    });
    pi.on("tool_execution_end", ({ parentToolCallId, result }) => {
      if (parentToolCallId !== undefined) return;
      if (result.terminate === true && !yielding) {
        yielding = true;
        for (const sibling of siblings) sibling.terminate = true;
      }
      if (yielding) result.terminate = true;
      else siblings.push(result);
    });
  }
  if (context.agent_chat === true) return;
  if (context.todo_list_enabled === true && context.task_id) {
    const controlChars = /[\u0000-\u001f\u007f-\u009f]/;
    const validStatuses = new Set(["pending", "in_progress", "completed"]);
    pi.registerTool({
      name: "update_plan",
      label: "Update plan",
      executionMode: "sequential",
      promptSnippet: "Track the whole plan with at most one in_progress step, even during parallel work.",
      promptGuidelines: [
        "Use update_plan for 3+ distinct steps, explicit checklists or scope changes. Skip routine single steps.",
        "Continue the saved plan in the user’s language. Update it when steps change and before handoff. Mark only verified work completed. Tracking never replaces checks, delegation, submission or review.",
      ],
      description: "Replace the complete plan with 1-50 single-line steps (1-500 characters each). At most one step may be in_progress.",
      parameters: Type.Object({
        plan: Type.Array(
          Type.Object({
            step: Type.String({ minLength: 1, maxLength: 500 }),
            status: StringEnum(["pending", "in_progress", "completed"] as const),
          }, { additionalProperties: false }),
          { minItems: 1, maxItems: 50 },
        ),
      }, { additionalProperties: false }),
      async execute(_id, params): Promise<AgentToolResult<PlanReceipt>> {
        const fail = (msg: string) => ({
          content: [{ type: "text" as const, text: `Error: ${msg}` }],
          details: { error: msg },
          isError: true,
        });
        const plan = (params as { plan?: unknown } | undefined)?.plan;
        if (!Array.isArray(plan) || plan.length < 1 || plan.length > 50) {
          return fail("plan must be an array of 1 to 50 items.");
        }
        const normalized: Todo[] = [];
        let inProgressCount = 0;
        let completedCount = 0;
        let activeStep = "";
        for (let i = 0; i < plan.length; i++) {
          const item = plan[i] as { step?: unknown; status?: unknown } | null;
          if (!item || typeof item !== "object" || Array.isArray(item)) {
            return fail(`Item ${i + 1} must be an object.`);
          }
          if (typeof item.step !== "string") {
            return fail(`Item ${i + 1} is missing a valid step string.`);
          }
          const text = item.step.trim();
          if (!text) {
            return fail(`Item ${i + 1} step cannot be empty.`);
          }
          if (Array.from(text).length > 500) {
            return fail(`Item ${i + 1} step cannot exceed 500 characters.`);
          }
          if (controlChars.test(text)) {
            return fail(`Item ${i + 1} step cannot contain control characters or newlines.`);
          }
          if (typeof item.status !== "string" || !validStatuses.has(item.status)) {
            return fail(`Item ${i + 1} status must be pending, in_progress, or completed.`);
          }
          const status = item.status as Todo["status"];
          if (status === "in_progress") {
            inProgressCount++;
            if (inProgressCount > 1) {
              return fail("At most 1 item may have status in_progress.");
            }
            activeStep = text;
          }
          if (status === "completed") completedCount++;
          normalized.push({ text, status });
        }
        const summary = activeStep
          ? `Submitted ${normalized.length} plan item(s) (${completedCount}/${normalized.length} completed, active: ${activeStep})`
          : `Submitted ${normalized.length} plan item(s) (${completedCount}/${normalized.length} completed)`;
        return {
          content: [{ type: "text" as const, text: summary }],
          details: { token: context.token, todos: normalized },
        };
      },
    });
  }

  const { evidence_db, task_id } = context;
  if (!context.disable_evidence_tools) pi.registerTool({
    name: "search_evidence",
    promptSnippet: "Find evidence IDs by text or kind.",
    label: "Search task evidence",
    description: "Search available evidence by text or kind. Results are excerpts. Use offset for the next page of 25.",
    parameters: Type.Object({
      query: Type.Optional(Type.String({ maxLength: 200 })),
      kind: Type.Optional(Type.String({ maxLength: 80 })),
      offset: Type.Optional(Type.Integer({ minimum: 0 })),
    }),
    async execute(_id, args) {
      if (!evidence_db || !task_id) {
        const query = (args.query ?? "").toLowerCase();
        const offset = args.offset ?? 0;
        const matching = context.evidence.filter((item) =>
          (!args.kind || item.kind === args.kind) && JSON.stringify(item).toLowerCase().includes(query));
        return reply(material(matching.slice(offset, offset + 25).map((item) => ({
          id: item.id, kind: item.kind, untrusted_excerpt: material(item).slice(0, 400),
        }))) || "No matching records.");
      }
      const events = queryEvidence(evidence_db, (db) => db.prepare(
        "SELECT id,kind,revision,created_at,substr(coalesce(json_extract(data,'$.summary')," +
        "json_extract(data,'$.text'),json_extract(data,'$.message'),json_extract(data,'$.reason')),1,400) AS untrusted_excerpt FROM events " +
        "WHERE task_id=? AND instr(lower(data),lower(?))>0 AND (?='' OR kind=?) " +
        "ORDER BY id DESC LIMIT 25 OFFSET ?",
      ).all(task_id, args.query ?? "", args.kind ?? "", args.kind ?? "", args.offset ?? 0));
      return reply(material(events) || "No matching records.");
    },
  });

  if (!context.disable_evidence_tools) pi.registerTool({
    name: "read_evidence",
    promptSnippet: "Read evidence by ID.",
    label: "Read task evidence",
    description: "Read an evidence record by ID. Pass next_offset as offset to continue.",
    parameters: Type.Object({
      id: Type.Integer({ minimum: 1 }),
      offset: Type.Optional(Type.Integer({ minimum: 0 })),
    }),
    async execute(_id, args) {
      const start = args.offset ?? 0;
      let item: { kind?: unknown; data?: unknown };
      if (evidence_db && task_id) {
        const event = queryEvidence(evidence_db, (db) => db.prepare(
          "SELECT id,kind,revision,created_at,data FROM events WHERE task_id=? AND id=?",
        ).get(task_id, args.id));
        if (!event) throw new Error("The evidence is outside this task.");
        item = { ...event, kind: event.kind, data: JSON.parse(String(event.data)) };
      } else {
        const supplied = context.evidence.find((event) => event.id === args.id);
        if (!supplied) throw new Error("The evidence was not supplied for this task.");
        item = supplied;
      }
      return evidencePage(item, start);
    },
  });

  // The scheduler applies staged operations after the final reply and a clean settlement.
  const preflight = context.operations?.some((tool) => tool.name === "inspect_candidate");
  let assigning = false;
  let authored = false;
  let followingUp = false;
  let submitted = false;
  let inspectedDraft = false;
  const checkedDocuments = new Set<string>();
  const documentReceipts = new Set<string>();
  const leadTools = new Set(["delegate_task", "read_submission"]);
  // Only document authors stage a draft. A development split may carry acceptance items.
  if (!preflight) leadTools.add("add_acceptance");

  for (const { name, description, parameters } of context.operations ?? []) {
    if (bridged.has(name) || retiredTools.has(name) || name === "task_status" || name === "update_plan") continue;
    if ((name === "delegate_task" || name === "follow_up") && (!workflow || context.github_editor)) continue;
    pi.registerTool({
      name, label: name, description, promptSnippet: description.split(/(?<=\.)\s+|\n/, 1)[0],
      parameters: Type.Unsafe<Record<string, unknown>>(parameters),
      // Editor sections, visual inspection, replies and final submission share staged state.
      executionMode: (context.github_editor === true || name === "delegate_task" ||
        (preflight && (name === "inspect_candidate" || name === "request_review" ||
          name === "follow_up" || name === "approve_review" || name === "request_changes")))
        ? "sequential" : undefined,
      async execute(_id, args, signal, _update, ctx) {
        if (context.github_editor === true) {
          const raw = await ctx.ui.input("orbita:editor:" + context.token, JSON.stringify({ name, args, call_id: _id }), { signal });
          if (!raw) throw new Error("GitHub Editor tool action interrupted.");
          const parsed = JSON.parse(raw) as {
            error?: string;
            text?: string;
            image_base64?: string;
            mime_type?: string;
            terminate?: boolean;
          };
          if (parsed.error) throw new Error(String(parsed.error));
          const content: Array<
            | { type: "text"; text: string }
            | { type: "image"; data: string; mimeType: string }
          > = [{ type: "text", text: typeof parsed.text === "string" ? parsed.text : raw }];
          if (typeof parsed.image_base64 === "string" && parsed.image_base64.length > 0) {
            content.push({
              type: "image",
              data: parsed.image_base64,
              mimeType: typeof parsed.mime_type === "string" ? parsed.mime_type : "image/png",
            });
          }
          return {
            content,
            ...(parsed.terminate === true ? { terminate: true } : {}),
            details: { token: context.token, operation: { name, args } },
          };
        }
        if (assigning && !leadTools.has(name)) {
          throw new Error("End the delegation turn and collect the results before submitting a draft.");
        }
        if (name === "follow_up") {
          if (authored || submitted) {
            return {
              ...reply(JSON.stringify({
                ok: false,
                recorded: false,
                code: "draft_in_progress",
                message: "Drafting has started. Finish and submit the candidate before requesting a follow-up.",
                allowed_next: ["inspect_candidate", "request_review"],
              })),
              isError: true,
              details: { accepted: false, business_status: "rejected", code: "draft_in_progress" },
            };
          }
          if (followingUp) {
            return {
              ...reply(JSON.stringify({
                ok: false,
                recorded: false,
                code: "duplicate_follow_up",
                message: "Follow-up already registered; reply with a summary to yield.",
                allowed_next: [],
              })),
              isError: true,
              details: { accepted: false, business_status: "duplicate", code: "duplicate_follow_up" },
            };
          }
          followingUp = true;
          return {
            ...reply("Follow-up registered. End this turn now and reply with a summary; the researcher will start after this turn. Wait for results before drafting."),
            details: { token: context.token, operation: { name, args } },
          };
        }
        const draftOperation = name === "request_review" || (preflight && name === "add_acceptance");
        if (followingUp && draftOperation) {
          return {
            ...reply(JSON.stringify({
              ok: false,
              recorded: false,
              code: "follow_up_pending",
              message: "Follow-up already registered; this draft operation was skipped. Reply with a summary.",
              allowed_next: [],
            })),
            isError: true,
            details: { accepted: false, business_status: "rejected", code: "follow_up_pending" },
          };
        }
        if (submitted && draftOperation) {
          return {
            ...reply(JSON.stringify({
              ok: false,
              recorded: false,
              code: "draft_already_submitted",
              message: "Draft already submitted for review; further edits are not recorded. Reply with a summary.",
              allowed_next: [],
            })),
            isError: true,
            details: { accepted: false, business_status: "rejected", code: "draft_already_submitted" },
          };
        }
        if (draftOperation) authored = true;
        if (name === "read_submission" || name === "amend_submission" || name === "adjudicate_dispute") {
          const raw = await ctx.ui.input("orbita:submission:" + context.token, JSON.stringify({ name, args, call_id: _id }), { signal });
          if (!raw) throw new Error(`Action ${name} interrupted.`);
          const parsed = JSON.parse(raw);
          if (parsed.error || parsed.ok === false) {
            return {
              ...reply(typeof parsed.message === "string" ? raw : JSON.stringify({ ok: false, recorded: false, code: parsed.code ?? "rejected", message: String(parsed.error ?? parsed.message ?? "Action rejected."), allowed_next: parsed.allowed_next ?? [] })),
              isError: true,
              details: { accepted: false, business_status: "rejected", code: parsed.code ?? "rejected" },
            };
          }
          // Preserve the full read_submission page returned by Rust.
          return {
            ...reply(raw),
            details: { token: context.token, operation: { name, args } },
          };
        }
        if (name === "delegate_task") {
          if (followingUp) throw new Error("Finish the pending follow-up before delegating again.");
          if (authored || submitted) throw new Error("Delegate before adding acceptance criteria or submitting for review.");
          if (!_id?.trim()) throw new Error("Missing delegation call ID.");
          if (signal?.aborted) throw new Error("Delegation interrupted.");
          const error = delegationError(args);
          if (error) throw new Error(error);
          const raw = await ctx.ui.input("orbita:orch:" + context.token, JSON.stringify({ name, args, call_id: _id }), { signal });
          if (!raw) throw new Error("Delegation interrupted.");
          const staged = JSON.parse(raw);
          if (staged?.error) throw new Error(String(staged.error));
          const { task_id, thread_id, mode } = staged ?? {};
          // Only a nested implementation has a distinct task and research thread.
          const node = (id: unknown) => typeof id === "string" && /^n_[a-f0-9]{32}$/.test(id);
          const validIDs = node(task_id) ? thread_id === task_id
            : typeof task_id === "string" && /^[a-f0-9]{32}$/.test(task_id) && (thread_id === task_id || thread_id === `n_${task_id}`);
          if (staged?.status !== "staged" || staged.recorded !== false || (mode !== "async" && mode !== "wait") ||
              (args.mode !== undefined && mode !== args.mode) ||
              staged.should_yield !== (mode === "wait") || !validIDs) {
            throw new Error("Missing or mismatched delegation reservation.");
          }
          assigning = true;
          const yieldBatch = mode === "wait";
          const next = yieldBatch
            ? "Yield after this batch. Results will be collected on resume."
            : "Continue independent work or finish this turn to release the batch.";
          return {
            ...reply(JSON.stringify({ ...staged, message: "IDs are reserved. Work can start only after clean settlement and scheduler validation. " + next })),
            ...(yieldBatch ? { terminate: true } : {}),
            details: { token: context.token, dispatch: true, operation: { name, args, delegation: { task_id, thread_id, mode } } },
          };
        }
        if (name === "remember_decision") {
          const response = await ctx.ui.input("orbita:memory:" + context.token, JSON.stringify({ name, args, call_id: _id }), { signal });
          if (!response) throw new Error("Lead action interrupted.");
          return reply(response);
        }
        if (name === "probe_check" && context.live_probe_check) {
          const response = await ctx.ui.input("orbita:probe_check:" + context.token, JSON.stringify(args), { signal });
          if (!response) throw new Error("Challenge probe interrupted.");
          const parsed = JSON.parse(response);
          if (parsed.error) throw new Error(String(parsed.error));
          return reply(parsed.text ?? response);
        }
        if (name === "check_document") {
          const key = JSON.stringify([args.path, args.quote, args.assessment]);
          if (documentReceipts.has(key)) return reply("Identical check already recorded; skipped duplicate receipt.");
          documentReceipts.add(key);
          const duplicate = checkedDocuments.has(String(args.path));
          checkedDocuments.add(String(args.path));
          const reminder = duplicate
            ? `This path was already checked; covered ${checkedDocuments.size} file(s).`
            : checkedDocuments.size === 1
              ? "Document check recorded. Challenge your own exclusion rationale before deciding: hold the failure facts fixed and trace the draft text up to the consequence against the user request."
              : `Document check recorded (covered ${checkedDocuments.size} distinct document(s)). Continue checking remaining documents.`;
          return {
            ...reply(reminder),
            details: { token: context.token, operation: { name, args } },
          };
        }
        if (preflight && (name === "approve_review" || name === "request_changes")) {
          const response = await ctx.ui.input("orbita:candidate:" + context.token, JSON.stringify({
            name,
            call_id: _id,
            args,
          }), { signal });
          if (!response) throw new Error("Review check interrupted.");
          const { pending, warning, error, receipt_id, preceding_receipt_id, business_status, message, idempotent } = JSON.parse(response);
          if (error) throw new Error(String(error));
          if (!Array.isArray(pending)) throw new Error("Missing review check results.");
          if (pending.length) {
            return {
              ...reply("Review decision not recorded. Complete missing items before resubmitting; completed checks need not be repeated.\n" + pending.join("\n")),
              details: { accepted: false, business_status: "pending", pending },
            };
          }
          if (!receipt_id || !["recorded", "revised", "conflict"].includes(business_status)) {
            throw new Error("Missing authenticated review decision receipt.");
          }
          const conflict = business_status === "conflict";
          const { revises, ...body } = args;
          const note = [warning, message, "Receipt " + receipt_id].filter(Boolean).join("\n");
          return {
            ...reply(note),
            details: {
              token: context.token, receipt_id, preceding_receipt_id, business_status, idempotent,
              accepted: !conflict,
              ...(conflict ? { attempted_args: args } : { operation: { name, args: body } }),
            },
          };
        }
        if (preflight && (name === "inspect_candidate" || name === "request_review")) {
          const response = await ctx.ui.input("orbita:candidate:" + context.token, JSON.stringify({ name, args, call_id: _id }), { signal });
          if (!response) throw new Error("Candidate inspection interrupted.");
          const result = JSON.parse(response);
          if (name === "inspect_candidate") {
            if (!result.error && result.totals && !args.path && !args.query && !args.link_kind) {
              const summarize = inspectedDraft && !args.include_report && response.length > 8000;
              inspectedDraft = true;
              if (summarize) {
                for (const key of ["tables", "paths", "broken_inbound_by_file", "broken_inbound_links"]) {
                  delete result[key];
                }
                result.details_hint = "Pass include_report=true for table, path, and broken inbound link details, or paginate with link_kind='inbound'.";
                return reply(JSON.stringify(result));
              }
            }
            return reply(response);
          }
          if (result.error) throw new Error(result.error);
          if (name === "request_review") {
            submitted = true;
            const { totals, broken_link_count, broken_inbound_count, baseline_incomplete } = result;
            const summary = JSON.stringify({ totals, broken_link_count, broken_inbound_count, baseline_incomplete });
            return {
              ...reply("Review request recorded; the full candidate draft will be revalidated on completion." + summary),
              details: { token: context.token, operation: { name, args } },
            };
          }
        }
        const note = "Recorded; takes effect after clean completion and validation. Continue working or reply directly.";
        return {
          ...reply(note),
          details: { token: context.token, operation: { name, args } },
        };
      },
    });
  }
}
