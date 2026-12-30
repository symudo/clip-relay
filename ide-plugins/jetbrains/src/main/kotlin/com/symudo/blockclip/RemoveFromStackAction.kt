package com.symudo.blockclip

import com.intellij.notification.NotificationType
import com.intellij.openapi.actionSystem.ActionUpdateThread
import com.intellij.openapi.actionSystem.AnAction
import com.intellij.openapi.actionSystem.AnActionEvent
import com.intellij.openapi.project.DumbAware

class RemoveFromStackAction : AnAction(), DumbAware {

    override fun getActionUpdateThread(): ActionUpdateThread = ActionUpdateThread.BGT

    override fun update(e: AnActionEvent) {
        val targets = BlockClipActionSupport.getTargetEntries(e, requireValid = false)
        e.presentation.isEnabledAndVisible = targets.isNotEmpty()
        e.presentation.text = BlockClipBundle.message("action.RemoveFromStack.text")
    }

    override fun actionPerformed(e: AnActionEvent) {
        val project = e.project ?: return
        val targets = BlockClipActionSupport.getTargetEntries(e, requireValid = false)
        if (targets.isEmpty()) return

        val stackService = ClipStackService.getInstance(project)
        var removedCount = 0
        for (target in targets) {
            removedCount += if (target.isDirectory) {
                stackService.removeByDirectory(target)
            } else {
                stackService.removeByFile(target)
            }
        }

        if (removedCount > 0) {
            BlockClipActionSupport.notify(
                project,
                BlockClipBundle.message("notification.stack.removed.file", removedCount, stackService.count()),
                NotificationType.INFORMATION
            )
        } else {
            BlockClipActionSupport.notify(
                project,
                BlockClipBundle.message("notification.stack.no.match"),
                NotificationType.WARNING
            )
        }
    }
}
