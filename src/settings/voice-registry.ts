// src/settings/voice-registry.ts
import { registry } from '@/core/ParameterRegistry'

registry.add({ key: 'asrModelDir', label: 'SenseVoice 模型目录', type: 'text', group: 'sherpa', always: true, placeholder: '留空使用默认资源目录', description: '含 model.int8.onnx + tokens.txt' })
registry.add({ key: 'ttsModelDir', label: 'VITS 模型目录', type: 'text', group: 'sherpa', always: true, placeholder: '模型所在文件夹的绝对路径', description: '含 model.onnx + tokens.txt + lexicon.txt' })
registry.add({ key: 'ttsSpeakerId', label: '音色编号', type: 'range', group: 'sherpa', always: true, defaultValue: 2, min: 0, max: 4, step: 1 })
registry.add({ key: 'ttsSpeed', label: '语速', type: 'range', group: 'sherpa', always: true, defaultValue: 1.0, min: 0.5, max: 2.0, step: 0.1, unit: 'x' })
registry.add({ key: 'numThreads', label: '推理线程', type: 'range', group: 'sherpa', always: true, defaultValue: 2, min: 1, max: 8, step: 1 })
