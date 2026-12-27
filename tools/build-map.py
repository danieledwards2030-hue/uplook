#!/usr/bin/env python3
"""Build assets/map/ from Natural Earth's public-domain files.

    pip install shapely mapbox_earcut numpy
    python3 tools/build-map.py FOLDER

FOLDER holds these files from https://github.com/nvkelso/natural-earth-vector (geojson/):
ne_50m_land, ne_50m_lakes, ne_50m_admin_0_boundary_lines_land, ne_50m_admin_0_countries,
ne_50m_admin_1_states_provinces, ne_50m_admin_1_states_provinces_lines and
ne_10m_populated_places_simple. crates/uplook/src/globe_map.rs reads the result.
"""

import json
import struct
import sys
from pathlib import Path

import mapbox_earcut as earcut
import numpy as np
from shapely import make_valid
from shapely.geometry import box, shape
from shapely.ops import unary_union

SRC = Path(sys.argv[1])
OUT = Path(__file__).resolve().parent.parent / "assets" / "map"
COAST, COUNTRY, STATE = 0, 1, 2
LINE_POINTS = 24


def features(name):
    return json.loads((SRC / f"{name}.geojson").read_text(encoding="utf-8"))["features"]


def points(coords):
    out = b""
    for lon, lat in coords:
        out += struct.pack("<hh", round(lon / 180 * 32767), round(lat / 90 * 32767))
    return out


def polygons(geometry):
    if geometry.geom_type == "Polygon":
        return [geometry]
    return [p for g in getattr(geometry, "geoms", []) for p in polygons(g)]


def land_cells(land, step):
    """Land cut into cells and then triangles, so far cells can be skipped."""
    cells = []
    for lon in range(-180, 180, step):
        for lat in range(-90, 90, step):
            verts, tris = [], []
            for poly in polygons(land.intersection(box(lon, lat, lon + step, lat + step))):
                rings = [list(r.coords)[:-1] for r in (poly.exterior, *poly.interiors)]
                flat = [p[:2] for r in rings for p in r]
                ends = np.cumsum([len(r) for r in rings]).astype(np.uint32)
                if len(flat) < 3:
                    continue
                found = earcut.triangulate_float64(np.array(flat, dtype=np.float64), ends)
                tris += [int(i) + len(verts) for i in found]
                verts += flat
            if tris:
                assert len(verts) < 65536 and len(tris) < 65536
                cells.append((verts, tris))
    return cells


def coast(land):
    """Outlines, without the cuts along the date line and the South Pole."""
    for poly in polygons(land):
        for ring in (poly.exterior, *poly.interiors):
            run = []
            for a, b in zip(ring.coords, ring.coords[1:]):
                cut = (abs(a[0]) > 179.99 and abs(b[0]) > 179.99) or max(a[1], b[1]) < -89.9
                if cut:
                    if len(run) > 1:
                        yield run
                    run = []
                else:
                    run = run or [a[:2]]
                    run.append(b[:2])
            if len(run) > 1:
                yield run


def lines(name, tolerance):
    for f in features(name):
        g = shape(f["geometry"]).simplify(tolerance)
        for part in getattr(g, "geoms", [g]):
            yield [p[:2] for p in part.coords]


def level(tolerance, step, smallest, with_states):
    def area(name):
        shapes = [make_valid(shape(f["geometry"])) for f in features(name)]
        kept = [p.simplify(tolerance) for g in shapes for p in polygons(g) if p.area > smallest]
        return unary_union([make_valid(p) for p in kept])

    land = area("ne_50m_land").difference(area("ne_50m_lakes"))
    cells = land_cells(land, step)
    runs = [(COAST, r) for r in coast(land)]
    runs += [(COUNTRY, r) for r in lines("ne_50m_admin_0_boundary_lines_land", tolerance)]
    if with_states:
        runs += [(STATE, r) for r in lines("ne_50m_admin_1_states_provinces_lines", tolerance)]
    chunks = [
        (kind, r[i : i + LINE_POINTS + 1])
        for kind, r in runs
        for i in range(0, len(r) - 1, LINE_POINTS)
    ]
    out = struct.pack("<I", len(cells))
    for verts, tris in cells:
        out += struct.pack("<HH", len(verts), len(tris)) + points(verts)
        out += struct.pack(f"<{len(tris)}H", *tris)
    out += struct.pack("<I", len(chunks))
    for kind, r in chunks:
        out += struct.pack("<HH", kind, len(r)) + points(r)
    print(len(cells), "cells", sum(len(t) for _, t in cells) // 3, "triangles", len(chunks), "lines")
    return out


def labels():
    """kind, first zoom, longitude, latitude, name. Zoom is the usual web map scale."""
    rows = []
    for f in features("ne_50m_admin_0_countries"):
        p = f["properties"]
        rows.append(("n", p["MIN_LABEL"], p["LABEL_X"], p["LABEL_Y"], p["NAME_EN"]))
    for f in features("ne_50m_admin_1_states_provinces"):
        p = f["properties"]
        rows.append(("s", p["min_label"], p["longitude"], p["latitude"], p["name_en"] or p["name"]))
    cities = sorted(
        features("ne_10m_populated_places_simple"),
        key=lambda f: (f["properties"]["min_zoom"], -f["properties"]["pop_max"]),
    )
    for f in cities:
        p = f["properties"]
        rows.append(("c", p["min_zoom"], p["longitude"], p["latitude"], p["name"]))
    return "".join(f"{k}\t{z:.1f}\t{x:.3f}\t{y:.3f}\t{n}\n" for k, z, x, y, n in rows if n)


OUT.mkdir(parents=True, exist_ok=True)
(OUT / "globe.bin").write_bytes(level(0.2, 10, 0.4, False) + level(0.015, 5, 0.0, True))
(OUT / "labels.tsv").write_text(labels(), encoding="utf-8")
