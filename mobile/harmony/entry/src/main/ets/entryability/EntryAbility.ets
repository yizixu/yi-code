import { Configuration, ConfigurationConstant, UIAbility } from '@kit.AbilityKit';
import { hilog } from '@kit.PerformanceAnalysisKit';
import { window } from '@kit.ArkUI';

export default class EntryAbility extends UIAbility {
  private mainWindow?: window.Window;

  private async updateBars(config: Configuration): Promise<void> {
    const dark = config.colorMode === ConfigurationConstant.ColorMode.COLOR_MODE_DARK;
    const foreground = dark ? '#FFFFFF' : '#19223C';
    try {
      await this.mainWindow?.setWindowSystemBarProperties({
        statusBarColor: '#00000000',
        navigationBarColor: '#00000000',
        statusBarContentColor: foreground,
        navigationBarContentColor: foreground
      });
    } catch (error) {
      hilog.error(0x0000, 'YiCode', 'Failed to update system bars: %{public}s', String(error));
    }
  }

  async onWindowStageCreate(stage: window.WindowStage): Promise<void> {
    try {
      this.mainWindow = stage.getMainWindowSync();
      await this.mainWindow.setWindowLayoutFullScreen(true);
      await this.updateBars(this.context.config);
      await stage.loadContent('pages/Index');
    } catch (error) {
      hilog.error(0x0000, 'YiCode', 'Failed to open the Web shell: %{public}s', String(error));
    }
  }

  onConfigurationUpdate(config: Configuration): void {
    this.updateBars(config);
  }

  onWindowStageDestroy(): void {
    this.mainWindow = undefined;
  }
}
