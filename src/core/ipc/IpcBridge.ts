import type { ExternalTaskHandle, DelegationResult, TaskBriefing, AgentDescriptor, DelegationSessionRecord, OpenNativeHint } from '@/core/delegation/types'
import type { ChatMessage } from '@/types/chat'
import type { SttTranscriptionResult } from '@/api/transcribe'

export interface CheckpointRequest {
  sessionId: string
  messages: ChatMessage[]
  projectId?: string
}

export interface PendingRequest {
  payload: CheckpointRequest
}

export interface IpcBridge {
  orchestratorSpawn(adapterName: string, briefing: TaskBriefing): Promise<ExternalTaskHandle>
  orchestratorCancel(taskId: string): Promise<void>
  orchestratorCollectResult(taskId: string, waitTimeoutSecs: number): Promise<DelegationResult>
  orchestratorListActive(): Promise<ExternalTaskHandle[]>
  orchestratorListAgents(): Promise<AgentDescriptor[]>
  orchestratorGetRecord(taskId: string): Promise<DelegationSessionRecord>
  orchestratorListRecords(limit?: number): Promise<DelegationSessionRecord[]>
  orchestratorReadTranscript(taskId: string, maxBytes?: number): Promise<string>
  orchestratorOpenNative(taskId: string): Promise<OpenNativeHint>
  tryAcquireWriter(sessionId: string): Promise<string>
  setPending(sessionId: string, payload: CheckpointRequest): Promise<void>
  releaseWriter(sessionId: string): Promise<PendingRequest | null>
  executeMcpTool(toolName: string, toolArgs: string, workspacePath: string): Promise<string>
  transcribeAudio(audio: Uint8Array): Promise<SttTranscriptionResult>
  runProjectCommand(cmd: string, cwd: string, timeoutSecs: number): Promise<{ passed: boolean; stdout: string; stderr: string; exit_code: number }>
  llmChat(messages: { role: string; content: string }[]): Promise<string>
}
