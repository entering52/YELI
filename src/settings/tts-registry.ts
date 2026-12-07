import { registry } from '@/core/ParameterRegistry'

registry.add({ key: 'apiUrl', label: 'API 地址', type: 'text', group: 'tts', always: true, placeholder: 'http://127.0.0.1:9880', description: 'GPT-SoVITS / OpenAI / MiMo TTS API 地址' })
registry.add({ key: 'speed', label: '语速', type: 'range', group: 'tts', always: true, defaultValue: 1.0, min: 0.25, max: 4.0, step: 0.1, unit: 'x' })
registry.add({ key: 'model', label: '模型名称', type: 'text', group: 'tts', always: true, defaultValue: 'tts-1', description: 'OpenAI: tts-1, MiMo: mimo-v2-tts' })
registry.add({ key: 'promptLang', label: '参考语种', type: 'select', group: 'tts', always: true, defaultValue: 'zh',
  options: [{ label: '中文', value: 'zh' }, { label: '英文', value: 'en' }, { label: '日文', value: 'ja' }] })
registry.add({ key: 'textLang', label: '合成语种', type: 'select', group: 'tts', always: true, defaultValue: 'zh',
  options: [{ label: '中文', value: 'zh' }, { label: '英文', value: 'en' }, { label: '日文', value: 'ja' }] })

registry.add({ key: 'apiKey', label: '访问密钥', type: 'text', group: 'tts', placeholder: 'sk-...', description: 'API Key (选填)' })
registry.add({ key: 'voiceId', label: '音色标识', type: 'text', group: 'tts', description: 'Voice ID (OpenAI: alloy/echo/...; MiMo: 参考平台文档)' })

const gptOnly = (d: Record<string, unknown>) => d.engineType === 'gpt-sovits'
registry.add({ key: 'refAudioPath', label: '参考音频路径', type: 'text', group: 'gptsovits', description: '参考音频的本地文件路径', dependsOn: gptOnly })
registry.add({ key: 'promptText', label: '参考音频文字', type: 'text', group: 'gptsovits', description: '参考音频里说的话', dependsOn: gptOnly })
registry.add({ key: 'gptWeightPath', label: 'GPT 权重路径', type: 'text', group: 'gptsovits', description: '用于模型热切换', dependsOn: gptOnly })
registry.add({ key: 'sovitsWeightPath', label: 'SoVITS 权重路径', type: 'text', group: 'gptsovits', description: '用于模型热切换', dependsOn: gptOnly })
