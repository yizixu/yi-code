import { UIAbility } from '@kit.AbilityKit';
import { hilog } from '@kit.PerformanceAnalysisKit';
import { window } from '@kit.ArkUI';

export default class EntryAbility extends UIAbility {
  async onWindowStageCreate(stage: window.WindowStage): Promise<void> {
    try {
      const mainWindow = stage.getMainWindowSync();
      await mainWindow.setWindowLayoutFullScreen(false);
      await stage.loadContent('pages/Index');
    } catch (error) {
      hilog.error(0x0000, 'YiCode', 'Failed to open the Web shell: %{public}s', String(error));
    }
  }
}
