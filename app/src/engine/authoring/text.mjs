// Use only Pi's model layer. No session, extension host, project files or agent loop.
import { readFileSync } from 'node:fs';
import { ModelRuntime, SettingsManager } from '@earendil-works/pi-coding-agent';
import { clampThinkingLevel, getSupportedThinkingLevels } from '@earendil-works/pi-ai';

const input = JSON.parse(readFileSync(0, 'utf8'));
process.chdir(process.env.TMPDIR);
const settings = SettingsManager.create(process.cwd());
const runtime = await ModelRuntime.create({allowModelNetwork: false});
try {
    if (runtime.getError() || settings.drainErrors().length) throw new Error('Invalid Pi settings');
    const available = runtime.getAvailableSnapshot();
    const selector = model => `${model.provider}/${model.id}`;
    const lookup = input.query === 'default_model';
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
    if (!model) {
        process.exitCode = lookup ? 2 : 5;
    } else if (lookup) {
        process.stdout.write(JSON.stringify(selector(model)));
    } else if (input.thinking && !getSupportedThinkingLevels(model).includes(input.thinking)) {
        process.exitCode = 3;
    } else {
        const level = input.thinking || clampThinkingLevel(model,
            settings.getModelThinkingLevel(model.provider, model.id) ?? settings.getDefaultThinkingLevel() ?? 'medium');
        const response = await runtime.completeSimple(model, {
            systemPrompt: input.system,
            messages: [{role: 'user', content: input.prompt, timestamp: Date.now()}],
        }, {reasoning: level === 'off' ? undefined : level, maxRetries: 0});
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
