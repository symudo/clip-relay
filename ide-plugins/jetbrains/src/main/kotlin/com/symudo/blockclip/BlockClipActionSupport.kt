package com.symudo.blockclip

import com.intellij.notification.NotificationAction
import com.intellij.notification.NotificationGroupManager
import com.intellij.notification.NotificationType
import com.intellij.openapi.actionSystem.ActionPlaces
import com.intellij.openapi.actionSystem.AnActionEvent
import com.intellij.openapi.actionSystem.CommonDataKeys
import com.intellij.openapi.editor.Editor
import com.intellij.openapi.fileEditor.FileDocumentManager
import com.intellij.openapi.project.Project
import com.intellij.openapi.vfs.VirtualFile

internal object BlockClipActionSupport {
    const val NOTIFICATION_GROUP_ID = "BlockClip Notification"

    fun notify(
        project: Project?,
        content: String,
        type: NotificationType,
        action: NotificationAction? = null
    ) {
        if (project != null && project.isDisposed) return
        val notification = NotificationGroupManager.getInstance()
            .getNotificationGroup(NOTIFICATION_GROUP_ID)
            .createNotification(content, type)
        if (action != null) {
            notification.addAction(action)
        }
        notification.notify(project)
    }

    fun createClearStackNotificationAction(project: Project): NotificationAction {
        return createClearStackNotificationAction(
            project = project,
            label = BlockClipBundle.message("action.ClearStack.short.text"),
            onClear = {
                ClipStackService.getInstance(project).clear()
                notify(
                    project,
                    BlockClipBundle.message("notification.stack.cleared"),
                    NotificationType.INFORMATION
                )
            }
        )
    }

    internal fun createClearStackNotificationAction(
        project: Project,
        label: String,
        onClear: () -> Unit
    ): NotificationAction {
        return NotificationAction.createSimpleExpiring(label) {
            if (project.isDisposed) return@createSimpleExpiring
            onClear()
        }
    }

    fun isPopupPlace(place: String): Boolean {
        return place == ActionPlaces.PROJECT_VIEW_POPUP ||
            place == ActionPlaces.EDITOR_TAB_POPUP ||
            place == ActionPlaces.EDITOR_POPUP
    }

    fun getSelectionEditor(e: AnActionEvent): Editor? {
        if (e.place == ActionPlaces.PROJECT_VIEW_POPUP || e.place == ActionPlaces.EDITOR_TAB_POPUP) {
            return null
        }
        val editor = e.getData(CommonDataKeys.EDITOR) ?: return null
        if (editor.isDisposed) return null
        return if (editor.selectionModel.hasSelection()) editor else null
    }

    fun getTargetEntries(
        e: AnActionEvent,
        requireValid: Boolean = true,
        includeEditorFallback: Boolean = true
    ): List<VirtualFile> {
        val fileArray = e.getData(CommonDataKeys.VIRTUAL_FILE_ARRAY)
        if (!fileArray.isNullOrEmpty()) {
            return if (requireValid) fileArray.filter { it.isValid } else fileArray.toList()
        }

        val singleFile = e.getData(CommonDataKeys.VIRTUAL_FILE)
        if (singleFile != null && (!requireValid || singleFile.isValid)) {
            return listOf(singleFile)
        }

        if (!includeEditorFallback) {
            return emptyList()
        }

        if (e.place == ActionPlaces.PROJECT_VIEW_POPUP || e.place == ActionPlaces.EDITOR_TAB_POPUP) {
            return emptyList()
        }

        val editor = e.getData(CommonDataKeys.EDITOR)
        val document = editor?.document
        if (document != null) {
            val virtualFile = FileDocumentManager.getInstance().getFile(document)
            if (virtualFile != null && (!requireValid || virtualFile.isValid)) {
                return listOf(virtualFile)
            }
        }

        return emptyList()
    }
}
