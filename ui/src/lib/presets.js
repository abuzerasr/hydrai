// Starting points for common providers. Only the address and format are filled in.
export const PRESETS = [
  { id: 'codex-plan', label: 'Codex plan', hint: 'Use Hydrai inside Codex on your own ChatGPT plan. No key: Codex brings its sign-in.', kind: 'openai', base: 'https://chatgpt.com/backend-api/codex', nokey: true, models: ['gpt-6.2-sol', 'gpt-6.2-astra', 'gpt-6.1-terra', 'gpt-6-luna'] },
  { id: 'claude-plan', label: 'Claude Code plan', hint: 'Use Hydrai inside Claude Code on your own Claude plan. No key: Claude Code brings its sign-in.', kind: 'anthropic', base: 'https://api.anthropic.com/v1', nokey: true, models: ['claude-opus-5-5', 'claude-sonnet-5-5', 'claude-haiku-5-5', 'claude-fable-5-2'] },
  { id: 'openai', label: 'OpenAI', hint: 'GPT models', kind: 'openai', base: 'https://api.openai.com/v1' },
  { id: 'anthropic', label: 'Anthropic', hint: 'Claude models', kind: 'anthropic', base: 'https://api.anthropic.com/v1' },
  { id: 'openrouter', label: 'OpenRouter', hint: 'Hundreds of models, one key', kind: 'openai', base: 'https://openrouter.ai/api/v1' },
  { id: 'deepseek', label: 'DeepSeek', hint: 'DeepSeek chat and reasoner', kind: 'openai', base: 'https://api.deepseek.com/v1' },
  { id: 'gemini', label: 'Google Gemini', hint: 'Through Google’s OpenAI-style address', kind: 'openai', base: 'https://generativelanguage.googleapis.com/v1beta/openai' },
  { id: 'venice', label: 'Venice', hint: 'Private, uncensored models', kind: 'openai', base: 'https://api.venice.ai/api/v1' },
  { id: 'groq', label: 'Groq', hint: 'Very fast open models', kind: 'openai', base: 'https://api.groq.com/openai/v1' },
  { id: 'mistral', label: 'Mistral', hint: 'Mistral and Codestral', kind: 'openai', base: 'https://api.mistral.ai/v1' },
  { id: 'runner', label: 'AI subscriptions', hint: 'Claude Code, Codex, Gemini CLI on your plans. Usually found by itself: see “Found on this server”.', kind: 'openai', base: 'http://runner:7734/v1' },
  { id: 'ollama', label: 'Ollama', hint: 'Models on your own machine', kind: 'openai', base: 'http://host.docker.internal:11434/v1', nokey: true },
  { id: 'custom', label: 'Something else', hint: 'Any OpenAI- or Anthropic-style API', kind: 'openai', base: '' },
];
