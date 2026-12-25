/* Full-screen red/blue checkerboard for scripts/x11-wm-click-test.sh.
 *
 * An override-redirect window below the window manager's windows, so the
 * desktop behind Lemrinux has known sharp 8 px tiles. The test then proves
 * the compositor is really blurring: sharp red/blue outside the window and
 * in its rounded cut-outs, averaged/tinted colour inside the glass.
 *
 * Build: gcc -O2 -o pattern-backdrop x11-pattern-backdrop.c -lX11
 */
#include <X11/Xlib.h>
#include <X11/Xutil.h>

int main(void) {
    Display *d = XOpenDisplay(NULL);
    if (!d) return 1;
    int s = DefaultScreen(d);
    int w = DisplayWidth(d, s), h = DisplayHeight(d, s);
    XSetWindowAttributes a = {0};
    a.override_redirect = True;
    a.background_pixel = 0;
    a.event_mask = ExposureMask | StructureNotifyMask;
    Window win = XCreateWindow(d, RootWindow(d, s), 0, 0, (unsigned)w, (unsigned)h, 0,
        CopyFromParent, InputOutput, CopyFromParent,
        CWOverrideRedirect | CWBackPixel | CWEventMask, &a);
    if (!win) return 1;
    XStoreName(d, win, "LemrinuxPatternBackdrop");
    GC gc = XCreateGC(d, win, 0, NULL);
    XMapWindow(d, win);
    for (;;) {
        XEvent ev;
        XNextEvent(d, &ev);
        if (ev.type == Expose) {
            /* #ff3030 and #2030ff, the colours sampled by the test. */
            XSetForeground(d, gc, 0xff3030);
            XFillRectangle(d, win, gc, 0, 0, (unsigned)w, (unsigned)h);
            XSetForeground(d, gc, 0x2030ff);
            for (int y = 0; y < h; y += 8)
                for (int x = ((y / 8) & 1) ? 0 : 8; x < w; x += 16)
                    XFillRectangle(d, win, gc, x, y, 8, 8);
            XFlush(d);
        }
    }
}
