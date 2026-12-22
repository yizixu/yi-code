import { common } from '@kit.AbilityKit';
import { webview } from '@kit.ArkWeb';
import { BusinessError } from '@kit.BasicServicesKit';
import { scanBarcode, scanCore } from '@kit.ScanKit';
import { matchesLocalUrl } from './LocalSite';

interface ScanReply {
  link?: string | null;
  error?: boolean;
}

export class ScanBridge {
  private scanning: boolean = false;
  private result: string = '';

  private readonly controller: webview.WebviewController;
  private readonly getContext: () => common.Context | undefined;

  constructor(controller: webview.WebviewController, getContext: () => common.Context | undefined) {
    this.controller = controller;
    this.getContext = getContext;
  }

  private trustedCaller(): boolean {
    try {
      // The bridge is injected into frames as well as the main page. Check both URLs.
      return matchesLocalUrl(this.controller.getUrl()) &&
        matchesLocalUrl(this.controller.getLastJavascriptProxyCallingFrameUrl());
    } catch (_) {
      return false;
    }
  }

  startScan(): boolean {
    if (!this.trustedCaller() || this.scanning) {
      return false;
    }
    const context = this.getContext();
    if (context === undefined) {
      return false;
    }
    this.result = '';
    this.scanning = true;
    this.scan(context);
    return true;
  }

  private async scan(context: common.Context): Promise<void> {
    let reply: ScanReply;
    try {
      // ScanKit's default system UI already has camera permission.
      const result = await scanBarcode.startScanForResult(context, {
        scanTypes: [scanCore.ScanType.QR_CODE], enableMultiMode: false, enableAlbum: true
      });
      reply = { link: result.originalValue };
    } catch (error) {
      reply = (error as BusinessError).code === 1000500002 ? { link: null } : { error: true };
    }
    this.result = JSON.stringify(reply);
    this.scanning = false;
  }

  takeScanResult(): string {
    if (!this.trustedCaller()) {
      return '{"error":true}';
    }
    const result = this.result;
    this.result = '';
    return result;
  }
}
