import { invokeRpc } from '@/api/rpc'

export function runProjectCommand(cmd: string, cwd: string, timeoutSecs: number): Promise<{ passed: boolean; stdout: string; stderr: string; exit_code: number }> {
  return invokeRpc<{ passed: boolean; stdout: string; stderr: string; exit_code: number }>({ type: 'runProjectCommand', cmd, cwd, timeoutSecs })
}
