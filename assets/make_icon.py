#!/usr/bin/env python3
# Generates the Open Nexys logo (assets/icon.svg): two interlinked impossible triangles.
# Requires shapely:  pip install shapely  &&  python3 assets/make_icon.py > assets/icon.svg
# Open Nexys logo: two interlinked impossible (Penrose) triangles.
# Painter's algorithm in exact geometry (shapely); faces of the same shade are merged
# so outlines only appear where the shade changes and around the silhouette.
import math, sys
from shapely.geometry import Polygon, box
from shapely.ops import unary_union
from shapely import affinity

L, W = 9.0, 1.0                     # beam length / width (slim beams, big openings)
S_LOCAL = 10.0                      # local drawing scale
A = dict(x=44, y=52, rot=-90)       # up-pointing, level
B = dict(x=70, y=78, rot=90)        # down-pointing
SCALE = 0.64
OVER_CLIP = [(49, 47), (70, 47), (70, 62), (49, 62)]  # where B passes over A (design coords)
SHADES = {"top": "#f4f5f7", "x": "#6b7280", "y": "#b8bdc6"}
BG, STROKE = "#1e293b", "#111827"

C30 = math.cos(math.radians(30))

def proj(p):
    x, y, z = p
    return ((x - y) * C30 * S_LOCAL, ((x + y) * 0.5 - z) * S_LOCAL)

def beam_faces(b):
    (x0, x1), (y0, y1), (z0, z1) = b
    return [
        ("y", [(x0, y1, z0), (x1, y1, z0), (x1, y1, z1), (x0, y1, z1)]),
        ("x", [(x1, y0, z0), (x1, y1, z0), (x1, y1, z1), (x1, y0, z1)]),
        ("top", [(x0, y0, z1), (x1, y0, z1), (x1, y1, z1), (x0, y1, z1)]),
    ]

BEAMS = {
    "X": ((0, L), (0, W), (0, W)),
    "Y": ((L - W, L), (0, L), (0, W)),
    "Z": ((L - W, L), (L - W, L), (0, L)),
}

def triangle_layers():
    """(shade, polygon) list in drawing order for one centred triangle (pointing right)."""
    pts = [proj((x, y, z)) for b in BEAMS.values() for x in b[0] for y in b[1] for z in b[2]]
    cx = (max(p[0] for p in pts) + min(p[0] for p in pts)) / 2
    cy = (max(p[1] for p in pts) + min(p[1] for p in pts)) / 2
    def poly(face):
        return Polygon([(px - cx, py - cy) for px, py in map(proj, face)])
    out = []
    for name in ("X", "Y", "Z"):
        out += [(s, poly(f)) for s, f in beam_faces(BEAMS[name])]
    # The impossible join: the X beam redrawn over Z around the origin's projection.
    o = proj((0, 0, 0))
    r = 1.6 * S_LOCAL
    join = box(o[0] - cx - r, o[1] - cy - r, o[0] - cx + r, o[1] - cy + r)
    out += [(s, poly(f).intersection(join)) for s, f in beam_faces(BEAMS["X"])]
    return out

def place(layers, t):
    res = []
    for s, g in layers:
        g = affinity.scale(g, SCALE, SCALE, origin=(0, 0))
        g = affinity.rotate(g, t["rot"], origin=(0, 0))
        g = affinity.translate(g, t["x"], t["y"])
        res.append((s, g))
    return res

base = triangle_layers()
la, lb = place(base, A), place(base, B)
over = Polygon(OVER_CLIP)
# (shade, triangle, geometry): faces merge only with same-shade faces of the same triangle,
# so the edge where one triangle passes over the other keeps its outline.
order = [(s, "B", g) for s, g in lb] + [(s, "A", g) for s, g in la] + [(s, "B", g.intersection(over)) for s, g in lb]

# Painter's algorithm: each new layer hides what is under it.
regions = []  # (shade, triangle, geometry)
for s, t, g in order:
    if g.is_empty:
        continue
    regions = [(rs, rt, rg.difference(g)) for rs, rt, rg in regions]
    regions.append((s, t, g))
merged = {(s, t): unary_union([g for rs, rt, g in regions if (rs, rt) == (s, t)]).buffer(0)
          for s in SHADES for t in "AB"}

# Fit into the tile: centred, 100 px across.
allg = unary_union(list(merged.values()))
minx, miny, maxx, maxy = allg.bounds
k = 100 / max(maxx - minx, maxy - miny)
cx, cy = (minx + maxx) / 2, (miny + maxy) / 2

def fit(g):
    g = affinity.translate(g, -cx, -cy)
    g = affinity.scale(g, k, k, origin=(0, 0))
    return affinity.translate(g, 64, 64)

def path(g):
    polys = [g] if g.geom_type == "Polygon" else list(g.geoms)
    d = []
    for p in polys:
        if p.is_empty:
            continue
        for ring in [p.exterior, *p.interiors]:
            c = list(ring.coords)
            d.append("M" + " L".join(f"{x:.2f},{y:.2f}" for x, y in c[:-1]) + " Z")
    return " ".join(d)

parts = [f'<path d="{path(fit(merged[(s, t)]))}" fill="{SHADES[s]}" fill-rule="evenodd" stroke="{STROKE}" stroke-width="0.7" stroke-linejoin="round"/>'
         for t in "BA" for s in ("y", "x", "top") if not merged[(s, t)].is_empty]
print(f'''<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 128">
  <rect width="128" height="128" rx="26" fill="{BG}"/>
  {"".join(parts)}
</svg>''')
