package com.symudo.blockclip

object RelayPipeErrorFormatter {

    fun formatError(result: PushToRelayResult): String =
        formatError(result.errorCode, result.errorDetail) { key, params ->
            BlockClipBundle.message(key, *params)
        }

    internal fun formatError(
        errorCode: RelayPipeErrorCode?,
        errorDetail: String? = null,
        messageProvider: (String, Array<out Any>) -> String
    ): String {
        val detail = errorDetail?.trim()?.takeIf { it.isNotEmpty() }
        return when (errorCode) {
            RelayPipeErrorCode.ENDPOINT_MISSING ->
                messageProvider("notification.relay.error.endpointMissing", emptyArray())
            RelayPipeErrorCode.EXECUTABLE_NOT_FOUND ->
                messageProvider("notification.relay.error.executableNotFound", emptyArray())
            RelayPipeErrorCode.SPAWN_FAILED ->
                if (detail != null) {
                    messageProvider("notification.relay.error.spawnFailed.detail", arrayOf(detail))
                } else {
                    messageProvider("notification.relay.error.spawnFailed", emptyArray())
                }
            RelayPipeErrorCode.INGEST_FAILED ->
                if (detail != null) {
                    messageProvider("notification.relay.error.ingestFailed.detail", arrayOf(detail))
                } else {
                    messageProvider("notification.relay.error.ingestFailed", emptyArray())
                }
            RelayPipeErrorCode.READY_TIMEOUT ->
                messageProvider("notification.relay.error.readyTimeout", emptyArray())
            RelayPipeErrorCode.TRANSPORT_ERROR ->
                if (detail != null) {
                    messageProvider("notification.relay.error.transportError.detail", arrayOf(detail))
                } else {
                    messageProvider("notification.relay.error.transportError", emptyArray())
                }
            null ->
                messageProvider("notification.relay.error.unknown", emptyArray())
        }
    }
}
