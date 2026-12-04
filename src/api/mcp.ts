import { invokeRpc } from '@/api/rpc'

export function executeMcpTool(toolName: string, toolArgs: string, workspacePath: string): Promise<string> {
  return invokeRpc<string>({ type: 'executeMcpTool', toolName, toolArgs, workspacePath })
}
