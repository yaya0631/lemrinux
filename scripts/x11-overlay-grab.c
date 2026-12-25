/* Capture the live composited screen to a binary PPM image.
 *
 * A compositor draws the composited desktop into the X Composite overlay
 * window.  Reading the root window with XGetImage can return stale client
 * pictures while the overlay has the current frame (observed under Xvfb +
 * picom and some Xorg drivers), so capture the overlay while a compositor
 * owns _NET_WM_CM_S0.  When no compositor is running, or the overlay is not a
 * mapped full-screen window, fall back to the root window.
 *
 * Build: gcc -O2 -o x11-overlay-grab x11-overlay-grab.c -lX11 -lXcomposite
 */
#include <X11/Xlib.h>
#include <X11/Xutil.h>
#include <X11/extensions/Xcomposite.h>

#include <stdio.h>
#include <stdlib.h>

int main(int argc, char **argv) {
    if (argc != 2) {
        fprintf(stderr, "usage: %s <out.ppm>\n", argv[0]);
        return 2;
    }
    Display *d = XOpenDisplay(NULL);
    if (!d) {
        fprintf(stderr, "x11-overlay-grab: cannot open display\n");
        return 1;
    }
    int s = DefaultScreen(d);
    Window root = RootWindow(d, s);
    Window target = root;

    Atom cm = XInternAtom(d, "_NET_WM_CM_S0", False);
    if (cm && XGetSelectionOwner(d, cm) != None) {
        Window ov = XCompositeGetOverlayWindow(d, root);
        if (ov) {
            XWindowAttributes oa;
            if (XGetWindowAttributes(d, ov, &oa)
                && oa.map_state == IsViewable
                && oa.width == DisplayWidth(d, s)
                && oa.height == DisplayHeight(d, s)) {
                target = ov;
            }
        }
    }

    if (getenv("LEMRINUX_OVERLAY_GRAB_DEBUG")) {
        FILE *lf = fopen(getenv("LEMRINUX_OVERLAY_GRAB_DEBUG"), "a");
        if (lf) {
            fprintf(lf, "target=0x%lx root=0x%lx sel_owner=0x%lx\n",
                    (unsigned long)target, (unsigned long)root,
                    cm ? (unsigned long)XGetSelectionOwner(d, cm) : 0UL);
            fclose(lf);
        }
    }
    XWindowAttributes a;
    if (!XGetWindowAttributes(d, target, &a)) {
        fprintf(stderr, "x11-overlay-grab: XGetWindowAttributes failed\n");
        XCloseDisplay(d);
        return 1;
    }
    XImage *im = XGetImage(d, target, 0, 0, (unsigned)a.width,
                           (unsigned)a.height, AllPlanes, ZPixmap);
    if (!im) {
        fprintf(stderr, "x11-overlay-grab: XGetImage failed (%dx%d)\n",
                a.width, a.height);
        XCloseDisplay(d);
        return 1;
    }

    /* Resolve the TrueColor channel masks into 8-bit RGB. */
    unsigned long rm = im->red_mask, gm = im->green_mask, bm = im->blue_mask;
    int rsh = 0, gsh = 0, bsh = 0;
    while (rm && !(rm & 1)) { rm >>= 1; rsh++; }
    while (gm && !(gm & 1)) { gm >>= 1; gsh++; }
    while (bm && !(bm & 1)) { bm >>= 1; bsh++; }
    if (!rm) { rm = 0xff; rsh = 16; }
    if (!gm) { gm = 0xff; gsh = 8; }
    if (!bm) { bm = 0xff; bsh = 0; }

    size_t count = (size_t)a.width * (size_t)a.height;
    unsigned char *rgb = malloc(count * 3);
    if (!rgb) {
        fprintf(stderr, "x11-overlay-grab: out of memory\n");
        XDestroyImage(im);
        XCloseDisplay(d);
        return 1;
    }
    unsigned char *p = rgb;
    for (int y = 0; y < a.height; y++) {
        for (int x = 0; x < a.width; x++) {
            unsigned long v = XGetPixel(im, x, y);
            *p++ = (unsigned char)((((v & im->red_mask) >> rsh) * 255) / rm);
            *p++ = (unsigned char)((((v & im->green_mask) >> gsh) * 255) / gm);
            *p++ = (unsigned char)((((v & im->blue_mask) >> bsh) * 255) / bm);
        }
    }

    FILE *f = fopen(argv[1], "wb");
    if (!f) {
        perror("x11-overlay-grab: fopen");
        free(rgb);
        XDestroyImage(im);
        XCloseDisplay(d);
        return 1;
    }
    fprintf(f, "P6\n%d %d\n255\n", a.width, a.height);
    if (fwrite(rgb, 1, count * 3, f) != count * 3 || fclose(f) != 0) {
        fprintf(stderr, "x11-overlay-grab: write failed\n");
        free(rgb);
        XDestroyImage(im);
        XCloseDisplay(d);
        return 1;
    }
    free(rgb);
    XDestroyImage(im);
    XCloseDisplay(d);
    return 0;
}
