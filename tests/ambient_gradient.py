#!/usr/bin/env python3
"""Synthetic production-frame ambient gradient and stationary stripe gates.

Only reads screenshots supplied by the isolated compositor wrapper. It does
not inspect a user video, desktop, GPU capture, or player cache.
"""
import argparse
import math
import statistics
import struct
import subprocess
from pathlib import Path

W_SRC, H_SRC = 1280, 720


def write_frame(path, depth):
    # Top edge: broad opponent-chroma columns, uniform luma. Bottom edge:
    # exact dark neutral. Fade between the two well inside the fitted image
    # so the tested 60px margins do not share the diffusion footprint.
    scale = 1 if depth == 8 else 4

    def pack(values):
        if depth == 8:
            return bytes(values)
        return struct.pack('<' + 'H' * len(values), *(v * scale for v in values))

    def color_weight(y):
        return max(0., min(1., (400 - y) / 160))

    with open(path, 'wb') as f:
        for y in range(H_SRC):
            value = round(20 + 80 * color_weight(y))
            f.write(pack([value]) * W_SRC)
        # BT.709 limited-range Cb/Cr; exact neutral 128 in the bottom
        # 320 source rows. The alternating phase is fixed across top depth.
        for channel in (0, 1):
            for y in range(H_SRC // 2):
                weight = color_weight(y * 2 + .5)
                f.write(pack([
                    round(128 + (40 if ((x // 80) & 1) ^ channel else -40) * weight)
                    for x in range(W_SRC // 2)
                ]))


def load(path):
    with open(path, 'rb') as f:
        header = f.read(24)
    assert header[:8] == b'\x89PNG\r\n\x1a\n', 'expected isolated PNG screenshot'
    w, h = struct.unpack('>II', header[16:24])
    rgb = subprocess.check_output([
        'ffmpeg', '-nostdin', '-v', 'error', '-threads', '1', '-i', str(path),
        '-frames:v', '1', '-f', 'rawvideo', '-pix_fmt', 'rgb24', '-threads', '1', '-'
    ])
    assert len(rgb) == w * h * 3
    return w, h, rgb


def smooth(t):
    t = max(0., min(1., t))
    return t * t * (3. - 2. * t)


def rms(values):
    return math.sqrt(statistics.mean(v * v for v in values))


def expected_dark(d, margin):
    # Shader's dark neutral source has Y=20 (4 limited-range codes above
    # black). The original raw video feather and the outward falloff are
    # deliberately modeled independently of the captured pixel statistics.
    floor_gain = .90 + (.35 - .90) * smooth((margin - 12.) / (96. - 12.))
    gain = 1. + (.8 * floor_gain - 1.) * smooth(d / margin)
    feather = max(2.5, min(24., margin * .5))
    return 4. * 255. / 219. * (1. + (gain - 1.) * smooth(d / feather))


def metrics(w, h, data):
    margin = (h - w * H_SRC / W_SRC) / 2.
    assert margin >= 45., 'isolated output has insufficient letterbox margin'
    m = int(margin)
    lo, hi = w // 8, w - w // 8
    assert hi - lo >= 256
    # Use broad 16px column groups. Remove each row's mean first so a
    # small true outward gradient is not misclassified as a vertical bar.
    bins = [(x, x + 16) for x in range(lo, hi - 15, 16)]
    residuals = [0.] * len(bins)
    chroma_residuals = [0.] * len(bins)
    row_errors = []
    fractional_flat = 0
    max_chroma = 0
    bottom_rows = 0
    first_bottom = math.ceil(h - margin) + 1
    for y in range(first_bottom, h - 2):
        d = y + .5 - (h - margin)
        expected = expected_dark(d, margin)
        start = (y * w + lo) * 3
        row = data[start:start + 3 * (hi - lo)]
        rgb = [row[i:i+3] for i in range(0, len(row), 3)]
        grey = [sum(c) / 3. for c in rgb]
        opponent = [c[0] - c[2] for c in rgb]
        row_mean = statistics.mean(grey)
        opponent_mean = statistics.mean(opponent)
        row_errors.append(row_mean - expected)
        if abs(expected - round(expected)) > .22 and len(set(grey)) == 1:
            fractional_flat += 1
        max_chroma = max(max_chroma, max(max(c) - min(c) for c in rgb))
        for b, (x0, x1) in enumerate(bins):
            a, z = x0 - lo, x1 - lo
            residuals[b] += statistics.mean(grey[a:z]) - row_mean
            chroma_residuals[b] += statistics.mean(opponent[a:z]) - opponent_mean
        bottom_rows += 1
    cols = [v / bottom_rows for v in residuals]
    chroma_cols = [v / bottom_rows for v in chroma_residuals]

    # Verify the source is actually rendered in the intended lower video
    # region (rather than an empty window or player controls). Inside the
    # fitted image, neutral dark is close to 4.66 output codes.
    inside_y = math.floor(h - margin) - 24
    inside = [
        sum(data[(inside_y*w+x)*3:(inside_y*w+x)*3+3])/3
        for x in range(lo, hi)
    ]

    # A scalar falloff multiplying a fixed edge would preserve normalized
    # red-blue opponent contrast vertically. Average nearby pixels to avoid
    # one-code dither dominating the chroma metric. Compare both depth
    # contrast and profile change, not raw brightness.
    cbins = [(x,x+8) for x in range(lo,hi-7,8)]

    def chroma_profile(depth):
        center = m - 1 - depth
        profile = []
        for x0, x1 in cbins:
            r = b = 0
            for y in range(center-1,center+2):
                for x in range(x0,x1):
                    off = (y*w+x)*3
                    r += data[off]
                    b += data[off+2]
            profile.append((r-b)/max(1,r+b))
        mean = statistics.mean(profile)
        return [q-mean for q in profile]

    near, far = 26, m - 8
    shallow = chroma_profile(near)
    deep = chroma_profile(far)
    shallow_rms, deep_rms = rms(shallow), rms(deep)
    max_step = 0.
    old = shallow
    for d in range(near+1, far+1):
        now = chroma_profile(d)
        max_step = max(max_step,rms([a-b for a,b in zip(old,now)]))
        old = now

    return {
        'margin': margin,
        'interior_dark': statistics.mean(inside),
        'dark_rmse': rms(row_errors),
        'fractional_flat_rows': fractional_flat,
        'max_neutral_chroma': max_chroma,
        'vertical_luma_bin_peak': max(map(abs,cols)),
        'vertical_luma_bin_rms': rms(cols),
        'vertical_chroma_bin_peak': max(map(abs,chroma_cols)),
        'top_near_chroma_rms': shallow_rms,
        'top_far_chroma_ratio': deep_rms/max(shallow_rms,1e-9),
        'top_depth_change': rms([a-b for a,b in zip(shallow,deep)]),
        'top_depth_step': max_step,
    }


def gates(q):
    # Conservative pixel-level thresholds for the small isolated SDR target.
    # Existing dark_ambient.py and colored_ambient.py retain their stricter,
    # higher-resolution specialized acceptance; this combined test adds
    # column-correlated residuals and stationary-repeat evidence.
    errors = []
    if not 4. <= q['interior_dark'] <= 5.4:
        errors.append('synthetic dark video not visible')
    if q['dark_rmse'] > .10 or q['fractional_flat_rows'] > 2:
        errors.append('near-black fractional quantization bands')
    if q['max_neutral_chroma'] > 1 or q['vertical_chroma_bin_peak'] > .14:
        errors.append('neutral margin contains chromatic stripes')
    if q['vertical_luma_bin_peak'] > .16 or q['vertical_luma_bin_rms'] > .09:
        errors.append('persistent vertical brightness stripes')
    if (q['top_near_chroma_rms'] < .035 or
            q['top_far_chroma_ratio'] > .98 or
            q['top_depth_change'] < max(.015, .10*q['top_near_chroma_rms'])):
        errors.append('fixed-column chroma extrusion or no meaningful diffusion')
    if q['top_depth_step'] > .12:
        errors.append('abrupt chroma variation between adjacent outward rows')
    return errors


def negative_controls(w,h,original):
    # Prove the *measurement* rejects known artifacts. This is not a claim
    # the unchanged historical binary must fail on Mesa's software driver.
    m=int((h-w*H_SRC/W_SRC)/2)
    lo,hi=w//8,w-w//8
    luma=bytearray(original)
    chroma=bytearray(original)
    for y in range(math.ceil(h-(h-w*H_SRC/W_SRC)/2)+1,h-2):
        for x in range(lo,hi):
            i=(y*w+x)*3
            s=1 if ((x-lo)//16)&1 else -1
            for c in range(3):
                luma[i+c]=max(0,min(255,luma[i+c]+s))
            chroma[i]=max(0,min(255,chroma[i]+s))
            chroma[i+2]=max(0,min(255,chroma[i+2]-s))
    assert 'persistent vertical brightness stripes' in gates(metrics(w,h,luma)), 'luma detector lost sensitivity'
    assert 'neutral margin contains chromatic stripes' in gates(metrics(w,h,chroma)), 'chroma detector lost sensitivity'

    # Extrude the same shallow chroma profile into the deep rows. The
    # normalized detector must reject it regardless of any scalar gain.
    rays=bytearray(original)
    a,z=m-1-26,m-1-(m-8)
    for offset in (-1,0,1):
        ia,iz=(a+offset)*w*3,(z+offset)*w*3
        rays[iz:iz+w*3]=original[ia:ia+w*3]
    assert 'fixed-column chroma extrusion or no meaningful diffusion' in gates(metrics(w,h,rays)), 'depth detector lost sensitivity'

    # Replace the stationary stochastic dark rows by their nearest uniform
    # output code, preserving the intended mean ramp but removing dither.
    bands=bytearray(original)
    margin=(h-w*H_SRC/W_SRC)/2
    for y in range(math.ceil(h-margin)+1,h-2):
        code=round(expected_dark(y+.5-(h-margin),margin))
        i=(y*w+lo)*3
        bands[i:i+(hi-lo)*3]=bytes((code,))*((hi-lo)*3)
    assert 'near-black fractional quantization bands' in gates(metrics(w,h,bands)), 'quantization detector lost sensitivity'
    print('negative controls: vertical luma/chroma, fixed-depth rays and undithered ramps detected')


def repeat_check(w,h,a,b):
    m=int((h-w*H_SRC/W_SRC)/2)
    n=changed=peak=0
    for y in (*range(1,m-1),*range(h-m+1,h-1)):
        for x in range(w//8,w-w//8):
            i=(y*w+x)*3
            diff=max(abs(u-v) for u,v in zip(a[i:i+3],b[i:i+3]))
            n+=1
            changed+=diff!=0
            peak=max(peak,diff)
    print(f'stationary paused margins: changed {changed}/{n} ({changed/n:.5%}), max RGB delta {peak}')
    assert peak<=1 and changed/n<=.01, 'static paused ambient dither or rendering is not stationary'


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    sub=parser.add_subparsers(dest='command',required=True)
    frame=sub.add_parser('frame')
    frame.add_argument('path',type=Path)
    frame.add_argument('--depth',type=int,choices=(8,10),required=True)
    analyze=sub.add_parser('analyze')
    analyze.add_argument('first',type=Path)
    analyze.add_argument('repeat',type=Path)
    args=parser.parse_args()
    if args.command=='frame':
        write_frame(args.path,args.depth)
        return
    w,h,data=load(args.first)
    wr,hr,repeat=load(args.repeat)
    assert (w,h)==(wr,hr)
    q=metrics(w,h,data)
    for key,val in q.items():
        print(f'{key}: {val:.5f}')
    errors=gates(q)
    assert not errors, '; '.join(errors)
    repeat_check(w,h,data,repeat)
    negative_controls(w,h,data)
    print('production ambient gradient: PASS')
if __name__=='__main__':
    main()
