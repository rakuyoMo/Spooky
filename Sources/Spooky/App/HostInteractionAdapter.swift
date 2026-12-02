import Foundation
import SpookyDomain
import SpookyMacAdapters

// MARK: - HostInteractionAdapter

/// 为 `MacHostInteraction` 注入应用本地化面板文案，使适配器与会话层都不依赖 `AppLocalization`。
@MainActor
enum HostInteractionAdapter {
    /// 构造带 8 语言本地化面板文案的 macOS 桌面交互适配器。
    static func live() -> MacHostInteraction {
        MacHostInteraction(
            panelText: { kind in
                switch kind {
                case .exportSingleFile:
                    MacHostInteraction.PanelLabels()

                case .exportRevision:
                    MacHostInteraction.PanelLabels(
                        prompt: AppLocalization.text("export.prompt"),
                        nameFieldLabel: AppLocalization.text("export.nameLabel")
                    )

                case .savePatchDirectory:
                    MacHostInteraction.PanelLabels(
                        prompt: AppLocalization.text("patch.prompt")
                    )

                case .exportEntriesDirectory:
                    MacHostInteraction.PanelLabels(
                        prompt: AppLocalization.text("export.prompt")
                    )
                }
            },
            applicationPanelText: {
                MacHostInteraction.PanelLabels(
                    prompt: AppLocalization.text("action.open"),
                    message: AppLocalization.text("files.openWith.choose")
                )
            }
        )
    }
}
