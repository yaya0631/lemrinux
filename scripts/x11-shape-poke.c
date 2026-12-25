/*
 * Force picom v10's GLX backend to rebind a window texture.
 *
 * Under Xvfb/llvmpipe, GLX_EXT_texture_from_pixmap returns a snapshot of the
 * window pixmap.  picom's new backend only rebinds that pixmap when a window's
 * shape/geometry changes (WIN_FLAGS_PIXMAP_STALE); damage alone repaints the
 * already-bound texture, so a continuously redrawn window freezes in overlay
 * captures.  Briefly shrinking then restoring the WM frame window's bounding
 * shape marks the pixmap stale and makes picom upload the current frame.
 *
 * Test-only helper: regression tests call it right before grabbing the
 * composited overlay, then assert the real blurred/tinted result.
 *
 * Usage: x11-shape-poke <window-id> [hold-ms]
 */
#include <X11/Xlib.h>
#include <X11/extensions/shape.h>
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>

int main(int argc, char **argv) {
    if (argc < 2) {
        fprintf(stderr, "usage: %s <window-id> [hold-ms]\n", argv[0]);
        return 2;
    }
    Display *dpy = XOpenDisplay(NULL);
    if (!dpy) {
        fprintf(stderr, "shape-poke: cannot open display\n");
        return 1;
    }
    int event_base = 0, error_base = 0;
    if (!XShapeQueryExtension(dpy, &event_base, &error_base)) {
        fprintf(stderr, "shape-poke: XShape extension missing\n");
        XCloseDisplay(dpy);
        return 1;
    }
    Window win = (Window)strtoul(argv[1], NULL, 0);
    int hold_ms = argc > 2 ? atoi(argv[2]) : 60;
    if (hold_ms < 1) hold_ms = 1;

    XWindowAttributes attr;
    if (!XGetWindowAttributes(dpy, win, &attr) || attr.width < 1 || attr.height < 1) {
        fprintf(stderr, "shape-poke: bad window 0x%lx\n", win);
        XCloseDisplay(dpy);
        return 1;
    }

    int count = 0, ordering = 0;
    XRectangle *original =
        XShapeGetRectangles(dpy, win, ShapeBounding, &count, &ordering);
    /* Shrink the bounding box by one pixel, which is enough for picom to
     * mark the window's images stale and rebind the client pixmap. */
    XRectangle smaller = {
        0,
        0,
        (unsigned short)(attr.width > 1 ? attr.width - 1 : 1),
        (unsigned short)attr.height,
    };
    XShapeCombineRectangles(dpy, win, ShapeBounding, 0, 0, &smaller, 1,
                            ShapeSet, Unsorted);
    XSync(dpy, False);
    usleep((useconds_t)hold_ms * 1000);
    /* Restore the exact previous shape (or remove the shape mask if there
     * was none), so the composited frame is drawn uncut. */
    if (count > 0 && original) {
        XShapeCombineRectangles(dpy, win, ShapeBounding, 0, 0, original, count,
                                ShapeSet, Unsorted);
    } else {
        XShapeCombineMask(dpy, win, ShapeBounding, 0, 0, None, ShapeSet);
    }
    XSync(dpy, False);
    if (original) XFree(original);
    XCloseDisplay(dpy);
    return 0;
}
