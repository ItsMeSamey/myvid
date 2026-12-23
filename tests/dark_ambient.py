#!/usr/bin/env python3
"""Measure final composited screenshots of dark static ambient ramps.

Input files must be *isolated compositor output*, with the video fullscreen,
not a shader FBO grab. Source stripe fixture has 4 equally wide neutral
patches; each patch is uniform through the entire video. Decoded source
codes are known byte-exact; the fitted image is also checked to reject a false capture. Ambient gain is as in shader.
"""
import argparse
import math
import statistics
import struct
import subprocess

p=argparse.ArgumentParser(description=__doc__)
p.add_argument('image')
p.add_argument('--source',nargs=2,type=int,required=True)
p.add_argument('--strict',action='store_true')
a=p.parse_args()
with open(a.image,'rb') as f:
    signature=f.read(24)
assert signature[:8]==b'\x89PNG\r\n\x1a\n'
w,h=struct.unpack('>II',signature[16:24])
rgb=subprocess.check_output(['ffmpeg','-nostdin','-v','error','-threads','1','-i',a.image,
    '-frames:v','1','-f','rawvideo','-pix_fmt','rgb24','-threads','1','-'])
assert len(rgb)==w*h*3
def sample(x,y):
    i=3*(y*w+x)
    return rgb[i:i+3]
def smooth(t):
    t=max(0,min(1,t))
    return t*t*(3-2*t)
sw,sh=a.source
margin=(h-w*sh/sw)/2
assert margin>=10, 'require visible top margin'
extent=margin
floor_gain=.90+(.35-.90)*smooth((extent-12)/84)
feather=max(2.5,min(24,extent*.5))
errors=[]; chroma=0; detached=0; black=0; plateau_max=0
for stripe,code in enumerate((0,2,4,8)):
    lo=int(w*(stripe+.35)/4);hi=int(w*(stripe+.65)/4)
    values=[statistics.mean(sample(x,y)) for y in range(h//2-4,h//2+4) for x in range(lo,hi)]
    interior=statistics.mean(values)
    # Fitted centering and source stripe validation detects false captures
    # including desktop background, window geometry mismatch or EOF.
    if stripe==0:
        assert interior<.15,'source true black not rendered'
    else:
        assert abs(interior-code*255/219)<.6,'dark source stripe absent or incorrect range'
    rows=[];levels=[];errs=[]
    for y in range(int(margin)-1):
        d=margin-(y+.5)
        gain=1+(.8*floor_gain-1)*smooth(d/margin)
        expected=code*255/219*(1+(gain-1)*smooth(d/feather))
        strip=[sample(x,y) for x in range(lo,hi)]
        chroma=max(chroma,max(max(c)-min(c) for c in strip))
        samples=[statistics.mean(c) for c in strip]
        mean=statistics.mean(samples)
        err=mean-expected
        # More sensitive than merely counting distinct levels over all rows:
        # a whole row at one code around a fractional expected value is banding.
        if abs(expected-round(expected))>.22 and stripe:
            detached+=len(set(samples))==1
        if stripe==0:
            black=max(black,max(samples))
        else:
            errs.append(err)
        rows.append(mean);levels.append(len(set(samples)))
    if errs:
        errors+=errs
        longest=run=1
        for left,right in zip(rows,rows[1:]):
            run=run+1 if abs(left-right)<.025 else 1
            longest=max(longest,run)
        plateau_max=max(plateau_max,longest)
        print(f'stripe={stripe} inner={interior:.3f} mean_bias={statistics.mean(errs):+.3f} rmse={math.sqrt(statistics.mean(x*x for x in errs)):.3f} flat_row_count={levels.count(1)} plateau_rows={longest}')
rmse=math.sqrt(statistics.mean(x*x for x in errors))
print(f'fractional-flat rows={detached} max plateau={plateau_max} RMSE={rmse:.3f} chroma={chroma} true_black={black}')
if a.strict:
    assert black==0,'black lifted'
    assert chroma<=1,'chromatic dither'
    assert rmse<.04,'visible spatial quantization bias remains'
    assert detached<=2,'uniform code bands remain in fractional rows'
