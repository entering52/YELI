import { streamToPromise } from '@/composables/useChatStream'
import { orchestratorSpawn, orchestratorCancel, orchestratorCollectResult, orchestratorListActive, orchestratorListAgents, orchestratorGetRecord, orchestratorListRecords, orchestratorReadTranscript, orchestratorOpenNative, tryAcquireWriter, setPending, releaseWriter } from '@/api/orchestrator'
import { executeMcpTool } from '@/api/mcp'
import { transcribeAudio } from '@/api/transcribe'
import { runProjectCommand } from '@/api/command'
import { configGet, getProviders } from '@/api/config'
import type { ChatRequestMessage } from '@/types/config'
import type { IpcBridge, CheckpointRequest, PendingRequest } from './IpcBridge'
import type { ExternalTaskHandle, DelegationResult, TaskBriefing, AgentDescriptor, DelegationSessionRecord, OpenNativeHint } from '@/core/delegation/types'

export class TauriIpcBridge implements IpcBridge {
  async orchestratorSpawn(adapterName: string, briefing: TaskBriefing): Promise<ExternalTaskHandle> {
    return orchestratorSpawn(adapterName, briefing as unknown as Record<string, unknown>) as Promise<ExternalTaskHandle>
  }
  async orchestratorCancel(taskId: string): Promise<void> {
    return orchestratorCancel(taskId)
  }
  async orchestratorCollectResult(taskId: string, waitTimeoutSecs: number): Promise<DelegationResult> {
    return orchestratorCollectResult(taskId, waitTimeoutSecs) as Promise<DelegationResult>
  }
  async orchestratorListActive(): Promise<ExternalTaskHandle[]> {
    return orchestratorListActive() as Promise<ExternalTaskHandle[]>
  }
  async orchestratorListAgents(): Promise<AgentDescriptor[]> {
    return orchestratorListAgents() as Promise<AgentDescriptor[]>
  }
  async orchestratorGetRecord(taskId: string): Promise<DelegationSessionRecord> {
    return orchestratorGetRecord(taskId) as Promise<DelegationSessionRecord>
  }
  async orchestratorListRecords(limit?: number): Promise<DelegationSessionRecord[]> {
    return orchestratorListRecords(limit) as Promise<DelegationSessionRecord[]>
  }
  async orchestratorReadTranscript(taskId: string, maxBytes?: number): Promise<string> {
    return orchestratorReadTranscript(taskId, maxBytes)
  }
  async orchestratorOpenNative(taskId: string): Promise<OpenNativeHint> {
    return orchestratorOpenNative(taskId) as Promise<OpenNativeHint>
  }
  async tryAcquireWriter(sessionId: string): Promise<string> {
    return tryAcquireWriter(sessionId)
  }
  async setPending(sessionId: string, payload: CheckpointRequest): Promise<void> {
    return setPending(sessionId, payload)
  }
  async releaseWriter(sessionId: string): Promise<PendingRequest | null> {
    return releaseWriter(sessionId) as Promise<PendingRequest | null>
  }
  async executeMcpTool(toolName: string, toolArgs: string, workspacePath: string): Promise<string> {
    return executeMcpTool(toolName, toolArgs, workspacePath)
  }
  async transcribeAudio(audio: Uint8Array): Promise<import('@/api/transcribe').SttTranscriptionResult> {
    return transcribeAudio(audio)
  }
  async runProjectCommand(cmd: string, cwd: string, timeoutSecs: number): Promise<{ passed: boolean; stdout: string; stderr: string; exit_code: number }> {
    return runProjectCommand(cmd, cwd, timeoutSecs)
  }
  async llmChat(messages: { role: string; content: string }[]): Promise<string> {
    const providerInfoList = await getProviders()
    const activeId: string | null = await configGet<string | null>('providers.activeId')
    const provider = providerInfoList.find(p => p.id === activeId)
    if (!provider) throw new Error('No active AI provider configured')

    const { text, truncated } = await streamToPromise({
      session_id: `llmchat-${Date.now()}`,
      messages: messages as ChatRequestMessage[],
      system_prompt: '',
      provider: { id: provider.id, name: provider.name, provider: provider.provider, baseUrl: provider.baseUrl, modelName: provider.modelName, apiKey: '' },
      tools: [],
      workspace_path: '',
      temperature: 0.3,
      round: 0,
    })
    if (truncated) {
      console.warn('[llmChat] stream timed out, response may be truncated')
    }
    return text
  }
}
