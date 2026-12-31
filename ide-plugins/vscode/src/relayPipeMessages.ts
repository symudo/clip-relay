import type { PushToRelayResult, RelayPipeErrorCode } from './relayPipeClient'

export type RelayPipeTranslator = (message: string, ...args: Array<string | number | boolean>) => string

export function formatRelayPipeError(
  result: Pick<PushToRelayResult, 'errorCode' | 'errorDetail'>,
  t: RelayPipeTranslator
): string {
  const detail = result.errorDetail?.trim()
  const code: RelayPipeErrorCode | undefined = result.errorCode

  switch (code) {
    case 'ENDPOINT_MISSING':
      return t('ClipRelay endpoint not found. Please launch ClipRelay once first.')
    case 'EXECUTABLE_NOT_FOUND':
      return t('ClipRelay is not running and its executable path could not be found.')
    case 'SPAWN_FAILED':
      return detail ? t('Failed to auto-start ClipRelay: {0}', detail) : t('Failed to auto-start ClipRelay.')
    case 'INGEST_FAILED':
      return detail
        ? t('ClipRelay reported an ingest failure: {0}', detail)
        : t('ClipRelay reported an ingest failure.')
    case 'READY_TIMEOUT':
      return t('Attempted to start ClipRelay, but timed out waiting for the pipe to become ready.')
    case 'TRANSPORT_ERROR':
      return detail
        ? t('Failed to communicate with ClipRelay: {0}', detail)
        : t('Failed to communicate with ClipRelay.')
    default:
      return t('Unable to connect to ClipRelay.')
  }
}
