# Admit native quit before Workspace teardown

Sprite's final native quit callback arrives too late to retain windows for cleanup: GPUI clears them and gives final observers100ms. Add cancellable quit-request admission before teardown and route it to the existing single-window Workspace confirmation/cleanup owner. Default GPUI behavior stays allow; Workspace readiness is distinct from stopping and becomes true only after current and previously removed Pane cleanup completes, before its one follow-up quit request.

Cocoa uses `applicationShouldTerminate:` returning terminateCancel while cleanup runs, then retries ordinary termination after readiness. [Apple documents](https://developer.apple.com/documentation/appkit/nsapplication/terminate(_:)) that cancellation returns to the normal event loop, which lets existing asynchronous cleanup finish. A final on_app_quit observer or a new supervisor cannot provide this admission invariant. Forced App::shutdown, process kills and a Linux compositor termination after the loop exits remain irreversible; portable tests do not certify native Cocoa scheduling. Keep the existing vendored GPUI text patch and archive integrity contract alongside this additional platform seam.

## Admission and ownership

App’s request subscription is cancellable independently of irreversible
shutdown. Its active observers run in registration order, every observer must
allow, and nested evaluation refuses. Cocoa also guards nested native evaluation
while its callback is temporarily outside the platform lock. The callback’s
fallible App borrow refuses if another App borrow is active. The optional
Platform callback defaults to no-op for backward compatibility on other
platforms; this change does not centrally gate Linux’s App::quit or claim its
post-event-loop termination can be canceled.

Workspace’s constructor retains the subscription for its lifetime and captures
only a weak entity. Both the production window and headless test constructors
therefore install the same gate without a strong retain cycle or a detached
process-wide listener. Sprite currently creates one window. Multiwindow
coordination is outside this repair. Native requests use existing quit-scope
confirmation and invoke the existing shutdown coordinator. The first confirmed
request always refuses; its one asynchronous platform retry will be admitted
after readiness. Even a zero-task shutdown marks readiness before that retry.
Every preexisting shortcut, native window close and last-pane path uses the same
readiness transition; stopping alone never admits termination.

Current and previously removed Pane cleanup keep their existing background
tasks and Workspace ownership. No global registry, supervisor, new worker or
blocking GUI join is added. Tests release deterministic cleanup gates in both
orders and retain the window until completion, then invoke real App admission
and finally irreversible shutdown. The earlier forced-shutdown red remains
evidence of the original bypass, not a promise to cancel forced shutdown.

Apple’s official Objective-C enum declaration specifies NSUInteger, represented
here as usize; cancel is0 and now is1. Its termination documentation says cancel
returns to the main event loop. Portable tests execute the production delegate
body with a lock adapter and cover cancellation, nested refusal, callback
restoration and readiness. Native Cocoa compilation, selector ABI, repeated
Dock/system requests and final retry scheduling still need macOS qualification.
See `vendor/gpui.provenance.md` for the primary-source chain and exact preserved
archive-plus-patch contract.
