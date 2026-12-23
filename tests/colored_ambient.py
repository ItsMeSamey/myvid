#!/usr/bin/env python3
"""Compare actual isolated baseline/candidate compositor output.

The normalized red-blue opponent channel cancels the shared falloff gain,
so fixed-color column extrusion is measurable independently of brightness.
Interior exact byte equality and local depth smoothness are separate gates.
"""
import argparse, math, struct, subprocess
parser=argparse.ArgumentParser(description=__doc__)
parser.add_argument('baseline');parser.add_argument('candidate')
parser.add_argument('--source',nargs=2,type=int,required=True)
a=parser.parse_args()
def load(path):
    with open(path,'rb') as f: header=f.read(24)
    assert header[:8]==b'\x89PNG\r\n\x1a\n'
    w,h=struct.unpack('>II',header[16:24])
    rgb=subprocess.check_output(['ffmpeg','-nostdin','-v','error','-threads','1','-i',path,'-frames:v','1','-f','rawvideo','-pix_fmt','rgb24','-threads','1','-'])
    assert len(rgb)==w*h*3
    return w,h,rgb
w,h,base=load(a.baseline);w2,h2,cand=load(a.candidate)
assert (w,h)==(w2,h2)
sw,sh=a.source;extent=int((h-w*sh/sw)/2)
assert extent>=32,'need visible colored margin'
def rgb(data,x,y):
    i=3*(y*w+x);return data[i:i+3]
def chroma(data,x,y):
    r,g,b=rgb(data,x,y)
    return (r-b)/max(1,r+b)
def rms(a):return math.sqrt(sum(v*v for v in a)/len(a))
def patch_width(data,d):
    y=extent-1-d
    profile=[max(0,chroma(data,x,y)) for x in range(w*5//12,w*7//12)]
    peak=max(profile)
    assert peak>.05, 'localized chroma patch absent'
    return sum(v>=peak*.5 for v in profile),sum(profile)/peak,peak
for name,data in [('base',base),('candidate',cand)]:
    short=25;deep=extent-8
    shallow=[chroma(data,x,extent-1-short) for x in range(w//10,w*9//10)]
    far=[chroma(data,x,extent-1-deep) for x in range(w//10,w*9//10)]
    delta=rms([x-y for x,y in zip(shallow,far)])
    grad=rms([chroma(data,x,y+1)-chroma(data,x,y) for y in range(9,extent-27) for x in range(w//10,w*9//10,4)])
    print(f'{name}: shallow opponent RMS {rms(shallow):.4f}; far {rms(far):.4f}; depth-change {delta:.4f}; adjacent-depth RMS {grad:.4f}')
    near_width,near_area,near_peak=patch_width(data,short)
    far_width,far_area,far_peak=patch_width(data,deep)
    print(f'{name}: localized half-maximum width {near_width}→{far_width}; normalized area {near_area:.2f}→{far_area:.2f}; peak {near_peak:.3f}→{far_peak:.3f}')
    if name=='base':
        baseline_delta=delta
        baseline_width=near_width
    else:
        assert delta>max(.04,baseline_delta*1.4) and grad<.12
        assert abs(near_width-baseline_width)<=max(5,baseline_width*.12),'near-edge detail changed'
        assert far_width>=near_width*1.20 and far_area>near_area*1.1,'outward patch not diffused'
for y in range(h//3,2*h//3):
    assert base[(y*w+w//6)*3:(y*w+w*5//6)*3]==cand[(y*w+w//6)*3:(y*w+w*5//6)*3],'interior video changed'
print('central movie RGB byte-identical')
