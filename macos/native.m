#import <AppKit/AppKit.h>
#import <PDFKit/PDFKit.h>
#import <WebKit/WebKit.h>

static NSData *png(NSImage *image) {
    if (!image) return nil;
    NSBitmapImageRep *bitmap = [NSBitmapImageRep imageRepWithData:image.TIFFRepresentation];
    return [bitmap representationUsingType:NSBitmapImageFileTypePNG properties:@{}];
}

void *yi_pdf_page(const void *bytes, size_t len, uint32_t index, uint32_t *count, size_t *size) {
    @autoreleasepool {
        PDFDocument *document = [[PDFDocument alloc] initWithData:[NSData dataWithBytes:bytes length:len]];
        if (document.isLocked || index >= document.pageCount) return NULL;
        *count = (uint32_t)document.pageCount;
        PDFPage *page = [document pageAtIndex:index];
        NSData *data = png([page thumbnailOfSize:NSMakeSize(1800, 1800) forBox:kPDFDisplayBoxCropBox]);
        if (!data.length) return NULL;
        *size = data.length;
        void *buffer = malloc(*size);
        if (buffer) memcpy(buffer, data.bytes, *size);
        return buffer;
    }
}

// All WebKit calls and delegate notifications run on the AppKit main thread.
extern bool yi_web_event(void *ctx, const char *kind, const char *url, const char *value,
                         bool back, bool forward, int status);
extern void yi_web_snapshot_done(void *ctx, const void *bytes, size_t length);

@interface YiBrowser : NSView <WKNavigationDelegate, WKUIDelegate, WKScriptMessageHandler>
@property(nonatomic) WKWebView *web;
@property(nonatomic) void *context;
@property(nonatomic, copy) NSString *requested;
@property(nonatomic, copy) NSString *committed;
@end

@implementation YiBrowser
- (BOOL)isFlipped { return YES; }
- (BOOL)send:(const char *)kind value:(NSString *)value status:(int)status {
    if (!self.context) return NO;
    return yi_web_event(self.context, kind, (self.web.URL.absoluteString ?: @"").UTF8String,
                        (value ?: @"").UTF8String, self.web.canGoBack, self.web.canGoForward, status);
}
- (void)webView:(WKWebView *)view decidePolicyForNavigationAction:(WKNavigationAction *)action
    decisionHandler:(void (^)(WKNavigationActionPolicy))decide {
    NSString *url = action.request.URL.absoluteString;
    if (!action.targetFrame) {
        [self send:"popup" value:url status:action.navigationType == WKNavigationTypeLinkActivated];
        decide(WKNavigationActionPolicyCancel);
        return;
    }
    if (!action.targetFrame.mainFrame) {
        decide(WKNavigationActionPolicyAllow);
        return;
    }
    BOOL explicit = [self.requested isEqualToString:url];
    self.requested = nil;
    BOOL allow = self.context && yi_web_event(self.context, "request", (self.committed ?: @"").UTF8String,
        (url ?: @"").UTF8String, explicit, action.navigationType == WKNavigationTypeLinkActivated, 0);
    decide(allow ? WKNavigationActionPolicyAllow : WKNavigationActionPolicyCancel);
}
- (void)webView:(WKWebView *)view didCommitNavigation:(WKNavigation *)navigation {
    self.committed = view.URL.absoluteString;
    [self send:"commit" value:nil status:0];
}
- (void)webView:(WKWebView *)view didFinishNavigation:(WKNavigation *)navigation {
    [self send:"finish" value:view.title status:0];
}
- (void)webView:(WKWebView *)view didFailNavigation:(WKNavigation *)navigation withError:(NSError *)error {
    if (error.code != NSURLErrorCancelled) [self send:"finish" value:nil status:(int)error.code];
}
- (void)webView:(WKWebView *)view didFailProvisionalNavigation:(WKNavigation *)navigation withError:(NSError *)error {
    [self webView:view didFailNavigation:navigation withError:error];
}
- (void)webViewWebContentProcessDidTerminate:(WKWebView *)view {
    [self send:"terminate" value:nil status:0];
}
- (void)webViewDidClose:(WKWebView *)view {
    [self send:"close" value:nil status:0];
}
- (void)userContentController:(WKUserContentController *)controller didReceiveScriptMessage:(WKScriptMessage *)message {
    if (message.frameInfo.mainFrame && [message.body isKindOfClass:NSString.class])
        [self send:"message" value:message.body status:0];
}
@end

void *yi_web_create(NSView *parent, void *ctx, const unsigned char *profile) {
    YiBrowser *pane = [[YiBrowser alloc] initWithFrame:NSZeroRect];
    pane.context = ctx;
    pane.hidden = YES;
    pane.clipsToBounds = YES;
    WKWebViewConfiguration *config = [WKWebViewConfiguration new];
    NSUUID *identifier = [[NSUUID alloc] initWithUUIDBytes:profile];
    config.websiteDataStore = [WKWebsiteDataStore dataStoreForIdentifier:identifier];
    pane.web = [[WKWebView alloc] initWithFrame:NSZeroRect configuration:config];
    if (!pane.web) return NULL;
    [config.userContentController addScriptMessageHandler:pane name:@"yiCode"];
    pane.web.navigationDelegate = pane;
    pane.web.UIDelegate = pane;
    [pane addSubview:pane.web];
    [parent addSubview:pane];
    return (__bridge_retained void *)pane;
}

void yi_web_release(void *handle) {
    YiBrowser *pane = (__bridge_transfer YiBrowser *)handle;
    pane.context = NULL;
    pane.web.navigationDelegate = nil;
    pane.web.UIDelegate = nil;
    [pane.web.configuration.userContentController removeScriptMessageHandlerForName:@"yiCode"];
    [pane.web stopLoading];
    [pane removeFromSuperview];
}

bool yi_web_navigate(YiBrowser *pane, const char *address) {
    NSURL *url = [NSURL URLWithString:@(address)];
    if (!url) return false;
    pane.requested = url.absoluteString;
    if (url.fileURL) return [pane.web loadFileURL:url allowingReadAccessToURL:url] != nil;
    return [pane.web loadRequest:[NSURLRequest requestWithURL:url]] != nil;
}
void yi_web_layout(YiBrowser *pane, double x, double y, double w, double h,
                   double dx, double dy, double dw, double dh) {
    NSView *parent = pane.superview;
    pane.frame = NSMakeRect(x, parent.flipped ? y : parent.bounds.size.height - y - h, w, h);
    pane.web.frame = NSMakeRect(dx - x, dy - y, dw, dh);
    pane.hidden = NO;
}
void yi_web_visible(YiBrowser *pane, bool visible) { pane.hidden = !visible; }
void yi_web_zoom(YiBrowser *pane, double zoom) { pane.web.pageZoom = zoom; }
void yi_web_theme(YiBrowser *pane, bool dark, unsigned char r, unsigned char g, unsigned char b) {
    pane.web.appearance = [NSAppearance appearanceNamed:dark ? NSAppearanceNameDarkAqua : NSAppearanceNameAqua];
    pane.web.underPageBackgroundColor = [NSColor colorWithSRGBRed:r/255. green:g/255. blue:b/255. alpha:1];
}
void yi_web_focus(YiBrowser *pane, bool focus) {
    NSResponder *current = pane.window.firstResponder;
    if (focus) [pane.window makeFirstResponder:pane.web];
    else if ([current isKindOfClass:NSView.class] && [(NSView *)current isDescendantOf:pane])
        [pane.window makeFirstResponder:pane.superview];
}
void yi_web_reload(YiBrowser *pane) { [pane.web reload]; }
void yi_web_stop(YiBrowser *pane) { [pane.web stopLoading]; }
void yi_web_back(YiBrowser *pane) { [pane.web goBack]; }
void yi_web_forward(YiBrowser *pane) { [pane.web goForward]; }
void yi_web_clear(YiBrowser *pane) {
    [pane.web.configuration.websiteDataStore removeDataOfTypes:WKWebsiteDataStore.allWebsiteDataTypes
        modifiedSince:NSDate.distantPast completionHandler:^{}];
}
void yi_web_script(YiBrowser *pane, const char *script) {
    [pane.web evaluateJavaScript:@(script) completionHandler:nil];
}
void yi_web_snapshot(YiBrowser *pane, void *ctx) {
    [pane.web takeSnapshotWithConfiguration:nil completionHandler:^(NSImage *image, NSError *error) {
        NSData *data = png(image);
        yi_web_snapshot_done(ctx, data.bytes, data.length);
    }];
}
