import { webview } from '@kit.ArkWeb';
import { matchesLocalUrl, interceptRequest, START_URL } from '../web/LocalSite';
import { ScanBridge } from '../web/ScanBridge';

@Entry
@Component
struct Index {
  private readonly controller: webview.WebviewController = new webview.WebviewController();
  private readonly scanner: ScanBridge = new ScanBridge(this.controller, () => this.getUIContext().getHostContext());

  onBackPress(): boolean {
    try {
      if (this.controller.accessBackward()) {
        this.controller.backward();
        return true;
      }
    } catch (_) {
      // The controller can be detached while the page is closing.
    }
    return false;
  }

  build() {
    Stack() {
      Web({ src: START_URL, controller: this.controller })
        .width('100%')
        .height('100%')
        .expandSafeArea([SafeAreaType.SYSTEM, SafeAreaType.CUTOUT], [SafeAreaEdge.TOP, SafeAreaEdge.BOTTOM])
        .darkMode(WebDarkMode.Auto)
        .javaScriptAccess(true)
        .javaScriptProxy({
          object: this.scanner,
          name: 'YiCodeScanner',
          methodList: ['startScan', 'takeScanResult'],
          controller: this.controller
        })
        .domStorageAccess(true)
        .fileAccess(false)
        .mixedMode(MixedMode.None)
        .multiWindowAccess(false)
        .keyboardAvoidMode(WebKeyboardAvoidMode.RESIZE_CONTENT)
        .onLoadIntercept((event) => !matchesLocalUrl(event.data.getRequestUrl()))
        .onOverrideUrlLoading((request) => !matchesLocalUrl(request.getRequestUrl()))
        .onInterceptRequest((event) => {
          // ArkWeb accepts null to continue normal loading, but the SDK callback type omits it.
          return interceptRequest(event.request, this.getUIContext().getHostContext()?.resourceManager) as WebResourceResponse;
        })
    }
    .width('100%')
    .height('100%')
  }
}
