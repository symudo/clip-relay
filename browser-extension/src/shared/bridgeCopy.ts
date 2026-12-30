import type { NativeBridgeErrorCode, NativeBridgeStatus } from './messages'

export interface NativeBridgeErrorClassification {
  errorCode: NativeBridgeErrorCode
  diagnosticDetail: string
}

export interface NativeBridgeUserCopy {
  pillText: string
  emptyTitle: string
  emptyHint: string
}

export function classifyNativeBridgeError(rawError?: string | null): NativeBridgeErrorClassification {
  const detail = (rawError || '').trim()
  const lower = detail.toLowerCase()

  if (!detail) {
    return {
      errorCode: 'host_not_found',
      diagnosticDetail: 'No desktop companion host responded.'
    }
  }

  if (
    lower.includes('connectnative') ||
    lower.includes('not supported') ||
    lower.includes('unsupported') ||
    lower.includes('不支持')
  ) {
    return {
      errorCode: 'browser_unsupported',
      diagnosticDetail: detail
    }
  }

  if (lower.includes('timeout') || lower.includes('timed out') || detail.includes('超时')) {
    return {
      errorCode: 'timeout',
      diagnosticDetail: detail
    }
  }

  if (
    lower.includes('not found') ||
    lower.includes('forbidden') ||
    lower.includes('no such native application') ||
    lower.includes('access to the specified native messaging host is forbidden') ||
    detail.includes('未检测到') ||
    detail.includes('找不到')
  ) {
    return {
      errorCode: 'host_not_found',
      diagnosticDetail: detail
    }
  }

  if (
    lower.includes('exited') ||
    lower.includes('disconnected') ||
    lower.includes('closed') ||
    detail.includes('断开')
  ) {
    return {
      errorCode: 'disconnected',
      diagnosticDetail: detail
    }
  }

  return {
    errorCode: 'unknown',
    diagnosticDetail: detail
  }
}

export function describeNativeBridgeError(status?: Partial<NativeBridgeStatus> | null): NativeBridgeUserCopy {
  const code = status?.errorCode ?? classifyNativeBridgeError(status?.diagnosticDetail || status?.error).errorCode
  switch (code) {
    case 'browser_unsupported':
      return {
        pillText: '当前浏览器暂不支持',
        emptyTitle: '当前浏览器环境不支持桌面端本地连接',
        emptyHint: '请使用桌面版 Chrome、Edge 或 Firefox，或通过剪贴板粘贴归档导入。'
      }
    case 'timeout':
      return {
        pillText: '桌面端响应超时',
        emptyTitle: '连接 ClipRelay 桌面端超时',
        emptyHint: '请确认 ClipRelay 桌面端正常运行，然后点击「刷新」重试。'
      }
    case 'disconnected':
      return {
        pillText: '桌面连接已断开',
        emptyTitle: '与 ClipRelay 桌面端的连接已断开',
        emptyHint: '请点击「刷新」重新连接；如果移动过应用文件夹，请在 ClipRelay 设置中点击「重新连接」。'
      }
    case 'host_not_found':
      return {
        pillText: '未连接 ClipRelay 桌面端',
        emptyTitle: '尚未连接到 ClipRelay 桌面端',
        emptyHint: '请按上方 3 步完成浏览器连接；若移动过 ClipRelay 文件夹，请在桌面端设置中点击「一键修复连接」。'
      }
    default:
      return {
        pillText: '未连接 ClipRelay 桌面端',
        emptyTitle: '暂时无法连接 ClipRelay 桌面端',
        emptyHint: '请打开 ClipRelay 桌面端「设置 → 浏览器连接」检查连接状态，然后点击「刷新」。'
      }
  }
}
