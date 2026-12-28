// A made-up model. It speaks four APIs on one port, so most agents can be pointed at it, and it is
// a proxy too that lets nothing out. What it does depends on your message:
//   made-up slow 8    an answer that takes 8 seconds
//   made-up run       a command that needs your permission
//   made-up ask       a question to you with two answers
//   made-up fail      an error
//   anything else     a short answer
import http from "node:http";

const nap = (ms) => new Promise((done) => setTimeout(done, ms));
const RUN = /^(bash|shell|powershell|run_command|shell_command|exec_command|run_shell_command|execute)$/i;
const ASK = /^(ask_?user(_?question)?|ask_question|question|request_user_input)$/i;

/** The smallest value that fits a JSON schema. */
function fill(schema, folder, name = "") {
  if (!schema) return "x";
  // Codex runs a command in a sandbox and does not ask, if it can and if the model does not want more.
  if (schema.enum) return schema.enum.find((value) => value === "require_escalated") ?? schema.enum[0];
  const other = schema.anyOf ?? schema.oneOf;
  if (other) return fill(other[0], folder, name);
  const type = [schema.type].flat()[0]?.toLowerCase();
  if (type === "object") {
    const wanted = ([key]) => schema.required?.includes(key) || key === "choices" || key === "sandbox_permissions";
    return Object.fromEntries(Object.entries(schema.properties ?? {}).filter(wanted).map(([key, value]) => [key, fill(value, folder, key)]));
  }
  if (type === "array") {
    const length = Math.max(schema.minItems ?? 1, /options|choices/.test(name) ? 2 : 1);
    return Array.from({ length }, (_, i) => {
      const item = fill(schema.items, folder, name);
      return typeof item === "string" ? `${item}${i}` : item?.label ? { ...item, label: `label${i}` } : item;
    });
  }
  if (type === "boolean") return false;
  if (type === "number" || type === "integer") return 1000;
  if (/^(command|cmd|commandline)$/i.test(name)) return "mkdir made-by-tool";
  if (/^cwd$/i.test(name)) return folder;
  return name === "question" ? "Which one?" : name || "x";
}

/** What to answer: texts, each with a pause after it, and maybe a call of a tool. */
function plan(message, isResult, tools, folder) {
  if (isResult) return { texts: [["The tool is done.", 0]] };
  const [, word, seconds] = [...message.matchAll(/made-up (slow|run|ask|fail)(?: (\d+))?/g)].at(-1) ?? [];
  if (word === "slow") return { texts: Array.from({ length: (seconds ?? 8) * 2 }, (_, i) => [`word${i} `, 500]) };
  if (word === "fail") return { fail: true };
  const tool = word && tools.find((tool) => (word === "run" ? RUN : ASK).test(tool.name));
  if (word && !tool) return { texts: [[`No tool to ${word} among: ${tools.map((tool) => tool.name).join(" ")}`, 0]] };
  return tool ? { texts: [], call: { name: tool.name, args: fill(tool.schema, folder) } } : { texts: [["A short answer.", 0]] };
}

const RESULT = Symbol("the result of a tool");
/** What has come after the last answer of the model. Some agents add notes of their own to your
 *  message, and after an Esc your next message comes together with the result of a tool. */
function news(items, isModel, parts) {
  const all = items.slice(items.findLastIndex(isModel) + 1).flatMap(parts);
  const message = all.slice(all.lastIndexOf(RESULT) + 1).join("\n");
  return { message, isResult: all.includes(RESULT) && !/made-up \w/.test(message) };
}
const texts = (content) => (typeof content === "string" ? [content] : (content ?? []).map((part) => (part.type === "tool_result" || part.functionResponse ? RESULT : (part.text ?? ""))));
const id = () => Math.random().toString(36).slice(2);

/** Each API: how to find your message and the tools, and how to send the answer. */
const APIS = [
  {
    path: /\/messages(\?|$)/,
    read: (q) => ({
      ...news(q.messages ?? [], (m) => m.role === "assistant", (m) => texts(m.content)),
      tools: (q.tools ?? []).map((tool) => ({ name: tool.name, schema: tool.input_schema })),
      format: q.output_config?.format?.schema,
    }),
    async send({ texts, call }, reply, q) {
      const usage = { input_tokens: 9, output_tokens: 9, cache_creation_input_tokens: 0, cache_read_input_tokens: 0 };
      const stop = { stop_reason: call ? "tool_use" : "end_turn", stop_sequence: null };
      const about = { id: `msg_${id()}`, type: "message", role: "assistant", model: q.model, usage };
      const use = call && { type: "tool_use", id: `toolu_${id()}`, name: call.name };
      if (!q.stream) return reply.json({ ...about, ...stop, content: [...texts.map(([text]) => ({ type: "text", text })), ...(use ? [{ ...use, input: call.args }] : [])] });
      const send = (type, data) => reply.event({ type, ...data }, type);
      send("message_start", { message: { ...about, content: [], stop_reason: null, stop_sequence: null } });
      let index = 0;
      if (texts.length) {
        send("content_block_start", { index, content_block: { type: "text", text: "" } });
        for (const [text, pause] of texts) { send("content_block_delta", { index, delta: { type: "text_delta", text } }); await nap(pause); }
        send("content_block_stop", { index: index++ });
      }
      if (use) {
        send("content_block_start", { index, content_block: { ...use, input: {} } });
        send("content_block_delta", { index, delta: { type: "input_json_delta", partial_json: JSON.stringify(call.args) } });
        send("content_block_stop", { index });
      }
      send("message_delta", { delta: stop, usage: { output_tokens: 9 } });
      send("message_stop", {});
    },
  },
  {
    path: /\/chat\/completions/,
    read: (q) => ({
      ...news(q.messages ?? [], (m) => m.role === "assistant", (m) => (m.role === "tool" ? [RESULT] : texts(m.content))),
      tools: (q.tools ?? []).map((tool) => ({ name: tool.function?.name, schema: tool.function?.parameters })),
      format: q.response_format?.json_schema?.schema,
    }),
    async send({ texts, call }, reply, q) {
      const about = { id: id(), created: 1, model: q.model }, why = call ? "tool_calls" : "stop";
      const calls = call && [{ index: 0, id: `call_${id()}`, type: "function", function: { name: call.name, arguments: JSON.stringify(call.args) } }];
      const usage = { prompt_tokens: 9, completion_tokens: 9, total_tokens: 18 };
      if (!q.stream) return reply.json({ ...about, object: "chat.completion", choices: [{ index: 0, message: { role: "assistant", content: texts.map(([text]) => text).join("") || null, tool_calls: calls }, finish_reason: why }], usage });
      const send = (delta, finish_reason = null, more = {}) => reply.event({ ...about, object: "chat.completion.chunk", choices: [{ index: 0, delta, finish_reason }], ...more });
      for (const [content, pause] of texts) { send({ role: "assistant", content }); await nap(pause); }
      if (calls) send({ role: "assistant", content: null, tool_calls: calls });
      send({}, why, { usage });
      reply.raw("data: [DONE]\n\n");
    },
  },
  {
    path: /\/responses/,
    read: (q) => ({
      ...news(Array.isArray(q.input) ? q.input : [{ content: q.input }], (item) => item.role === "assistant" || /^reasoning$|_call$/.test(item.type ?? ""), (item) => (/_output$/.test(item.type ?? "") ? [RESULT] : texts(item.content))),
      tools: (q.tools ?? []).map((tool) => ({ name: tool.name ?? tool.type, schema: tool.parameters })),
      format: q.text?.format?.schema,
    }),
    async send({ texts, call }, reply) {
      let sequence_number = 0;
      const send = (type, data) => reply.event({ type, sequence_number: sequence_number++, ...data }, type);
      const response = { id: `resp_${id()}`, object: "response", status: "in_progress", output: [] }, output = [];
      send("response.created", { response });
      if (texts.length) {
        const item = { id: `msg_${id()}`, type: "message", role: "assistant" }, at = { item_id: item.id, output_index: 0, content_index: 0 };
        send("response.output_item.added", { output_index: 0, item: { ...item, status: "in_progress", content: [] } });
        send("response.content_part.added", { ...at, part: { type: "output_text", text: "", annotations: [] } });
        for (const [delta, pause] of texts) { send("response.output_text.delta", { ...at, delta }); await nap(pause); }
        const text = texts.map(([text]) => text).join("");
        output.push({ ...item, status: "completed", content: [{ type: "output_text", text, annotations: [] }] });
        send("response.output_text.done", { ...at, text });
        send("response.output_item.done", { output_index: 0, item: output[0] });
      }
      if (call) {
        const item = { id: `fc_${id()}`, type: "function_call", call_id: `call_${id()}`, name: call.name, arguments: JSON.stringify(call.args), status: "completed" };
        send("response.output_item.added", { output_index: output.length, item });
        send("response.output_item.done", { output_index: output.length, item });
        output.push(item);
      }
      const usage = { input_tokens: 9, input_tokens_details: { cached_tokens: 0 }, output_tokens: 9, output_tokens_details: { reasoning_tokens: 0 }, total_tokens: 18 };
      send("response.completed", { response: { ...response, status: "completed", output, usage } });
    },
  },
  {
    path: /generateContent/i,
    read: (q) => ({
      ...news(q.contents ?? [], (content) => content.role === "model", (content) => texts(content.parts)),
      tools: (q.tools ?? []).flatMap((tool) => tool.functionDeclarations ?? []).map((tool) => ({ name: tool.name, schema: tool.parametersJsonSchema ?? tool.parameters })),
      format: q.generationConfig?.responseJsonSchema ?? q.generationConfig?.responseSchema,
    }),
    async send({ texts, call }, reply, q, url) {
      const part = (part, finishReason) => ({ candidates: [{ index: 0, content: { role: "model", parts: [part] }, finishReason }], usageMetadata: { promptTokenCount: 9, candidatesTokenCount: 9, totalTokenCount: 18 } });
      const parts = [...texts.map(([text, pause]) => [{ text }, pause]), ...(call ? [[{ functionCall: { name: call.name, args: call.args } }, 0]] : [])];
      if (!/stream/i.test(url)) return reply.json(part(parts[0][0], "STOP"));
      for (const [i, [value, pause]] of parts.entries()) { reply.event(part(value, i === parts.length - 1 ? "STOP" : undefined)); await nap(pause); }
    },
  },
];

/** Starts the model. `turns` counts your messages and the results of tools, `busy` the answers that
 *  are not over. `log` has a line for each request, also for those that were not let out. */
export function start(folder) {
  const model = { log: [], turns: 0, busy: 0 };
  const server = http.createServer(async (request, response) => {
    let body = "";
    for await (const chunk of request) body += chunk;
    let q = {};
    try { q = JSON.parse(body); } catch {}
    const short = `${request.method} ${request.url.slice(0, 80)}`;
    const json = (value, status = 200) => response.writeHead(status, { "content-type": "application/json" }).end(JSON.stringify(value));
    const error = (status, message) => json({ type: "error", error: { type: "made_up", code: status, message } }, status);
    if (/^https?:/.test(request.url) && !/^http:\/\/(127\.0\.0\.1|localhost)[:\/]/.test(request.url)) { model.log.push(`not let out: ${short}`); return error(403, "nothing is let out"); }
    if (/count_?tokens/i.test(request.url)) return json({ input_tokens: 9, totalTokens: 9 });
    const api = request.method === "POST" && APIS.find((api) => api.path.test(request.url));
    if (!api) {
      model.log.push(`unknown: ${short}`);
      const about = { id: "made-up", object: "model", name: "models/made-up", supportedGenerationMethods: ["generateContent"], inputTokenLimit: 1e5, outputTokenLimit: 8e3 };
      return /\/models/.test(request.url) ? json({ object: "list", data: [about], models: [about] }) : error(404, "made-up server");
    }
    const { message, isResult, tools, format } = api.read(q);
    // Without tools it is a small question of the agent itself, for example about a title.
    const answer = tools.length ? plan(message, isResult, tools, folder) : { texts: [[format ? JSON.stringify(fill(format, folder)) : "Made-up title", 0]] };
    const about = isResult ? "the result of a tool" : (message.match(/made-up \w+( \d+)?/g)?.at(-1) ?? "no message of yours");
    model.log.push(`${short}: ${tools.length} tools, ${about} -> ${answer.call?.name ?? (answer.fail ? "error" : "text")}`);
    if (tools.length) model.turns++;
    if (answer.fail) return error(400, "made-up failure");
    model.busy++;
    response.on("close", () => model.busy--);
    const raw = (text) => { response.headersSent || response.writeHead(200, { "content-type": "text/event-stream", "cache-control": "no-cache" }); response.write(text); };
    await api.send(answer, { json, raw, event: (data, name) => raw(`${name ? `event: ${name}\n` : ""}data: ${JSON.stringify(data)}\n\n`) }, q, request.url);
    if (!response.writableEnded) response.end();
  });
  // Agents get this server as their proxy too.
  server.on("connect", (request, socket) => { model.log.push(`not let out: ${request.url}`); socket.on("error", () => {}); socket.end("HTTP/1.1 403 Forbidden\r\n\r\n"); });
  return new Promise((done) => server.listen(0, "127.0.0.1", () => done(Object.assign(model, { url: `http://127.0.0.1:${server.address().port}` }))));
}
