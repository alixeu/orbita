// Loaded explicitly by the isolated, stdin-closed Pi process. Never call
// sendUserMessage or session.prompt here, as either would start an agent loop.
import { readFileSync, writeFileSync } from 'node:fs';
import { buildSessionContext, convertToLlm } from '@earendil-works/pi-coding-agent';

export default function sample(pi) {
  let started = false;
  pi.on('session_start', async (_event, ctx) => {
    if (started) return;
    started = true;
    const request = JSON.parse(readFileSync(process.env.ORBITA_CONTEXT, 'utf8'));
    const model = ctx.model;
    const selected = model && `${model.provider}/${model.id}`;
    const send = result => writeFileSync(1, JSON.stringify({ type: 'orbita_sample', ...result }) + '\n');
    if (!model || request.model !== selected) {
      send({ model: selected });
      return;
    }
    if (typeof ctx.modelRegistry?.streamSimple !== 'function') {
      send({ model: selected, stopReason: 'unsupported' });
      return;
    }

    const [, ...entries] = readFileSync(request.session_file, 'utf8').trimEnd().split('\n').map(line => JSON.parse(line));
    const context = buildSessionContext(entries);
    const messages = convertToLlm(context.messages);
    for (const message of messages) {
      // Recent Pi versions replay tool declarations on system messages.
      // Preserve instructions, previous calls and their results only.
      if (message.role === 'system') {
        delete message.toolsAdded;
        delete message.toolsRemoved;
      }
    }
    messages.push({ role: 'user', content: request.prompt, timestamp: Date.now() });
    const response = await ctx.modelRegistry.streamSimple(model, { messages }, { maxRetries: 0 }).result();
    const valid = response.role === 'assistant' && Array.isArray(response.content)
      && response.content.every(block => block.type === 'thinking' || (block.type === 'text' && typeof block.text === 'string'));
    send({
      model: selected,
      stopReason: valid ? response.stopReason : 'invalid',
      text: valid ? response.content.filter(block => block.type === 'text').map(block => block.text).join('') : '',
      usage: response.usage ?? null,
    });
  });
}
