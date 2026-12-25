// The cells along one axis of the water's haze volumes that a group of 8 pixels stores, as [first, end).
//
// The title stores the cell of one pixel of the group. That fills a volume that has a cell for each group, as
// with the title's default settings. With volumetrics_raymarch_resolution_unclamped on, the volume has more
// cells than there are groups: the cells no pixel picks keep the cleared value, and what takes its haze from
// there gets none. Not the title's: a group then stores every cell whose centre lies on its pixels. The ranges
// of neighbouring groups meet, so each cell is stored by one group, none by two.
//
// own: the cell of the pixel the title picks. group: the group's number on the axis. inv: 1 / the image's
// pixels on the axis. cells: the volume's cells on the axis.
uint2 haze_cells(uint own, uint group, float inv, float cells)
{
    precise float groups = ceil(round(1.0f / inv) * 0.125f);
    if (!(cells > groups)) return uint2(own, own + 1u);
    precise float a = ceil(cells * (inv * float(group * 8u)) - 0.5f);
    precise float b = ceil(cells * (inv * float(group * 8u + 8u)) - 0.5f);
    uint first = uint(clamp(a, 0.0f, cells));
    uint end = uint(clamp(b, 0.0f, cells));
    return uint2(first, min(end, first + 8u));                    // a cell is no smaller than a pixel
}
