// Use only Pi's model layer. No session, extension host, project files or agent loop.
import { appendFileSync, readFileSync } from 'node:fs';
import { ModelRuntime, SettingsManager } from '@earendil-works/pi-coding-agent';
import { clampThinkingLevel, getSupportedThinkingLevels, parseStreamingJson } from '@earendil-works/pi-ai';

const input = JSON.parse(readFileSync(0, 'utf8'));
process.chdir(process.env.TMPDIR);
const settings = SettingsManager.create(process.cwd());
const runtime = await ModelRuntime.create({allowModelNetwork: false});
try {
    if (runtime.getError() || settings.drainErrors().length) throw new Error('Invalid Pi settings');
    const available = runtime.getAvailableSnapshot();
    const selector = model => `${model.provider}/${model.id}`;
    const lookup = input.query === 'models';
    const effort = m => clampThinkingLevel(m,
        settings.getModelThinkingLevel(m.provider, m.id) ?? settings.getDefaultThinkingLevel() ?? 'medium');
    let model;
    if (lookup) {
        const provider = settings.getDefaultProvider();
        const id = settings.getDefaultModel();
        if (provider && id) {
            model = available.find(m => m.provider === provider && m.id === id);
        } else if (!provider && !id && available.length === 1) {
            model = available[0];
        }
    } else {
        // The disclosed selector remains binding even if Pi's default has changed.
        model = available.find(m => selector(m) === input.model);
    }
    if (lookup) {
        process.stdout.write(JSON.stringify({
            selected: model ? selector(model) : null,
            models: available.map(m => ({id: selector(m), thinking: effort(m), levels: getSupportedThinkingLevels(m)})),
        }));
    } else if (!model) {
        process.exitCode = 5;
    } else if (input.thinking && !getSupportedThinkingLevels(model).includes(input.thinking)) {
        process.exitCode = 3;
    } else {
        const level = input.thinking || effort(model);
        const context = {
            systemPrompt: input.system,
            messages: [{role: 'user', content: input.prompt, timestamp: Date.now()}],
        };
        const options = {reasoning: level === 'off' ? undefined : level, maxRetries: 0};
        let response;
        if (input.progress) {
            const stream = runtime.streamSimple(model, context, options);
            // Progress contains structural counts only, never text, names or reasoning.
            let output = '';
            let count = 0;
            let last = 0;
            for await (const event of stream) {
                if (event.type === 'start') appendFileSync(input.progress, 'start\n');
                if (event.type === 'thinking_start') appendFileSync(input.progress, 'thinking\n');
                if (event.type === 'text_delta') {
                    output += event.delta;
                    count += Array.from(event.delta).length;
                    if (Date.now() - last >= 150) {
                        const partial = parseStreamingJson(output) ?? {};
                        const roles = Object.values(partial.roles ?? {});
                        const fields = ['name', 'description', 'prompt', 'action', 'tools', 'hooks']
                            .filter(key => Object.hasOwn(partial, key));
                        const stage = {
                            count, fields, roles: roles.length,
                            methods: roles.filter(role => typeof role?.prompt === 'string').length,
                            members: Array.isArray(partial.members) ? partial.members.length : 0,
                            delegations: roles.filter(role => role?.delegates).length,
                        };
                        appendFileSync(input.progress, `${JSON.stringify(stage)}\n`);
                        last = Date.now();
                    }
                }
            }
            response = await stream.result();
        } else {
            response = await runtime.completeSimple(model, context, options);
        }
        if (response.role !== 'assistant' || response.stopReason !== 'stop' ||
            !response.content.every(b => b.type === 'thinking' || (b.type === 'text' && typeof b.text === 'string'))) {
            process.exitCode = 4;
        } else {
            process.stdout.write(JSON.stringify(response.content.filter(b => b.type === 'text').map(b => b.text).join('')));
        }
    }
} finally {
    await runtime.dispose();
}
