#!/usr/bin/env python3
# Generates assets/icon.svg: python3 assets/make_icon.py "56,34 86,34 86,64 56,64" > assets/icon.svg
# Two interlinked triangular links in the shaded "impossible triangle" style.
import sys, math

def inset(tri, d):
    """Triangle whose edges are moved inward by d."""
    n = len(tri)
    lines = []
    cx = sum(p[0] for p in tri) / 3; cy = sum(p[1] for p in tri) / 3
    for i in range(n):
        (x1, y1), (x2, y2) = tri[i], tri[(i + 1) % n]
        dx, dy = x2 - x1, y2 - y1
        L = math.hypot(dx, dy)
        nx, ny = -dy / L, dx / L
        # point the normal inward
        mx, my = (x1 + x2) / 2, (y1 + y2) / 2
        if (cx - mx) * nx + (cy - my) * ny < 0:
            nx, ny = -nx, -ny
        lines.append(((x1 + nx * d, y1 + ny * d), (dx, dy)))
    pts = []
    for i in range(n):
        (p, r), (q, s) = lines[i - 1], lines[i]
        den = r[0] * s[1] - r[1] * s[0]
        t = ((q[0] - p[0]) * s[1] - (q[1] - p[1]) * s[0]) / den
        pts.append((p[0] + t * r[0], p[1] + t * r[1]))
    return pts

def poly(pts, fill, extra=""):
    d = " ".join(f"{x:.2f},{y:.2f}" for x, y in pts)
    return f'<polygon points="{d}" fill="{fill}"{extra}/>'

def link(tri, width, shades, edge):
    """A triangular bar: each side split into an outer and inner bevel face."""
    mid = inset(tri, width / 2)
    inner = inset(tri, width)
    out = []
    for i in range(3):
        j = (i + 1) % 3
        a, b = shades[i]
        out.append(poly([tri[i], tri[j], mid[j], mid[i]], a))
        out.append(poly([mid[i], mid[j], inner[j], inner[i]], b))
    outline = " ".join(f"{x:.2f},{y:.2f}" for x, y in tri)
    hole = " ".join(f"{x:.2f},{y:.2f}" for x, y in inner)
    out.append(f'<polygon points="{outline}" fill="none" stroke="{edge}" stroke-width="1.6" stroke-linejoin="round"/>')
    out.append(f'<polygon points="{hole}" fill="none" stroke="{edge}" stroke-width="1.6" stroke-linejoin="round"/>')
    return "\n".join(out)

S = 128
bg = "#db2777"          # brand pink, as before
edge = "#3b0a24"
W = 13                  # bar thickness
# Link A points up (left), link B points down (right), overlapping like the sketch.
A = [(14, 96), (50, 20), (88, 84)]
B = [(46, 52), (116, 46), (82, 112)]
# Penrose-like shading: each side has a light outer face and a darker inner face.
shA = [("#ffffff", "#c9cdd4"), ("#e5e7eb", "#8b919c"), ("#f3f4f6", "#5b6170")]
shB = [("#eef0f3", "#7d8492"), ("#ffffff", "#b4bac4"), ("#d9dce1", "#4d5361")]

clip = sys.argv[1] if len(sys.argv) > 1 else ""
svg = f'''<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {S} {S}">
  <rect width="{S}" height="{S}" rx="26" fill="{bg}"/>
  <defs>
    <clipPath id="over"><polygon points="{clip}"/></clipPath>
  </defs>
  <g>{link(B, W, shB, edge)}</g>
  <g>{link(A, W, shA, edge)}</g>
  <g clip-path="url(#over)">{link(B, W, shB, edge)}</g>
</svg>
'''
print(svg)
