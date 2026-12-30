package com.symudo.blockclip

import com.intellij.notification.NotificationAction
import com.intellij.notification.NotificationGroupManager
import com.intellij.notification.NotificationType
import com.intellij.openapi.actionSystem.ActionUpdateThread
import com.intellij.openapi.actionSystem.AnAction
import com.intellij.openapi.actionSystem.AnActionEvent
import com.intellij.openapi.project.DumbAware
import com.intellij.openapi.project.Project
import com.intellij.openapi.ui.Messages

class ClearStackAction : AnAction(), DumbAware {

    override fun getActionUpdateThread(): ActionUpdateThread = ActionUpdateThread.BGT

    override fun update(e: AnActionEvent) {
        val project = e.project
        val count = if (project != null && !project.isDisposed) ClipStackService.getInstance(project).count() else 0
        e.presentation.isEnabled = count > 0
        e.presentation.text = BlockClipBundle.message("action.ClearStack.text")
    }

    override fun actionPerformed(e: AnActionEvent) {
        val project = e.project ?: return
        executeClearStack(project)
    }

    companion object {
        fun executeClearStack(project: Project) {
            val stackService = ClipStackService.getInstance(project)
            val count = stackService.count()
            if (count == 0) {
                notify(project, BlockClipBundle.message("notification.stack.already.empty"), NotificationType.INFORMATION)
                return
            }
            val result = Messages.showYesNoDialog(
                project,
                BlockClipBundle.message("dialog.clear.stack.message", count),
                BlockClipBundle.message("dialog.clear.stack.title"),
                BlockClipBundle.message("action.ClearStack.short.text"),
                BlockClipBundle.message("dialog.cancel"),
                Messages.getWarningIcon()
            )
            if (result != Messages.YES) {
                return
            }
            clearWithUndo(project)
        }

        fun clearWithUndo(project: Project) {
            val stackService = ClipStackService.getInstance(project)
            val snapshot = stackService.getItems()
            if (snapshot.isEmpty()) return
            stackService.clear()
            notifyWithUndo(
                project,
                BlockClipBundle.message("notification.stack.cleared"),
                snapshot
            )
        }

        fun notifyWithUndo(project: Project, content: String, snapshot: List<ClipItem>) {
            if (project.isDisposed) return
            val notification = NotificationGroupManager.getInstance()
                .getNotificationGroup("BlockClip Notification")
                .createNotification(content, NotificationType.INFORMATION)
            notification.addAction(
                NotificationAction.createSimpleExpiring(BlockClipBundle.message("action.undo")) {
                    if (project.isDisposed) return@createSimpleExpiring
                    ClipStackService.getInstance(project).restoreSnapshot(snapshot)
                    notify(
                        project,
                        BlockClipBundle.message("notification.stack.restored", snapshot.size),
                        NotificationType.INFORMATION
                    )
                }
            )
            notification.notify(project)
        }

        private fun notify(project: Project?, content: String, type: NotificationType) {
            if (project != null && project.isDisposed) return
            NotificationGroupManager.getInstance()
                .getNotificationGroup("BlockClip Notification")
                .createNotification(content, type)
                .notify(project)
        }
    }
}
