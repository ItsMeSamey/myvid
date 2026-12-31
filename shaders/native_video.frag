#version 330 core
// Optional desktop gather gives four exact texels in one instruction.
// Both extensions are required for a component-selecting gather in GLSL
// 330. Core ES 300 and desktop without them use exact texelFetch instead.
// The extension guard is compile-time; no new GL capability is required.
#if !defined(GL_ES) && defined(GL_ARB_texture_gather) && defined(GL_ARB_gpu_shader5)
#extension GL_ARB_texture_gather : enable
#extension GL_ARB_gpu_shader5 : enable
#define MYVID_AREA_GATHER 1
#endif
#ifdef GL_ES
// ES defaults sampler2D precision to lowp, even with highp float.
// Preserve 10-bit decoder samples and fractional half-float history/atlas.
precision highp sampler2D;
#endif
// One destination pass: sample native YUV planes or RGB, apply adjustments,
// then blend the small shared effect texture. No intermediate effect image.
uniform sampler2D planeY;
uniform sampler2D planeUV;
uniform sampler2D planeV;
uniform sampler2D rgbFrame;
uniform sampler2D backdrop;
uniform sampler2D ambientGrid,ambientScratch;
uniform int ambientGridEnabled,ambientAxis;
uniform sampler2D bitmapSubtitle;
uniform int subtitleVisible;
uniform vec4 subtitleRect; // top-left in fitted video coordinates
uniform int flipVideo;
uniform int pixelLayout; // 0 RGB, 1 NV12/P010, 2 planar YUV
uniform int sourceTenBit; // only history area filtering precision
uniform mat3 yuvMatrix;
uniform vec3 yuvOffset;
uniform vec3 yuvScale;
uniform vec4 videoRect; // normalized destination x,y,width,height
uniform vec4 overlayRect;
uniform vec4 nestedOverlay1,nestedOverlay2,nestedOverlay3;
uniform int popupCount;
uniform vec4 tooltipRect;
uniform vec4 osdRect;
uniform vec4 stripRect;
uniform vec2 targetPixels;
uniform float overlayRadiusPx;
uniform float outputQuantization;
uniform vec4 sourceRect;
// Production compiles only the requested pass. References without this
// define retain the complete uniform-selected shader and all equations.
#ifdef MYVID_RENDER_PASS
const int historyPass=MYVID_RENDER_PASS;
#else
uniform int historyPass; // 0 presentation, 1 history, 2 phase, 3 prefilter, 4 composite tile, 5 Gaussian axis, 6 ambient diffusion atlas
#endif
uniform ivec2 framePixels;
uniform ivec2 prefilterPixels;
uniform int prefilterEnabled;
uniform int backdropPhase;
uniform int preserveMargins;
uniform float historyAlpha;
uniform vec2 backdropTexel;
uniform float brightness;
uniform float contrast;
uniform float saturation;
uniform float gammaValue;
uniform float hue;
uniform float ambientStrength;
uniform int ambientHistoryMissing; // default 0; direct margin fallback only
// Two RGBA state texels carry symmetric edge depth (16-bit), confidence, and a binary chroma-only reference flag
// for vertical/horizontal candidates. Never read back on the CPU.
uniform sampler2D embeddedState;
uniform int embeddedEnabled,embeddedPreviousValid,externalEdgeAxis,externalEdgeReady;
uniform int embeddedReproject,embeddedSuppress; // same upload: no vote; seeking: no proof
uniform float edgeHistoryAlpha,edgeHistoryFastAlpha,edgeHistoryLevels;
uniform float overlayStrength;
// Compact production effects. Legacy area/ambient tests leave mode 0.
#if defined(MYVID_RENDER_PASS) && MYVID_RENDER_PASS == 3
// NativeSurface::updateHistory admits this prefilter only with
// compactUniforms; noncompact area paths remain reference-only.
const int compactMode=1;
#else
uniform int compactMode;
#endif
uniform int compactPacked,compactOverlay,compactAmbientScene;
uniform ivec2 compactGrid,compactOrigin,compactSize;
uniform sampler2D compactScene;
// Native normalized Y/UV (or RGB) storage preserves component
// headroom and all 10-bit codes in four bytes, without clipping an
// affine RGB conversion before averaging/filtering/temporal mixing.
vec3 compactEncode(vec3 c){return clamp(c,0.,1.);}
vec3 compactDecode(vec3 c){return pixelLayout!=0?yuvMatrix*((c-yuvOffset)*yuvScale):c;}
vec2 compactCoord(vec2 p,float factor){
    vec2 extent=vec2(compactSize)*factor;
    vec2 cell=p*vec2(compactGrid)*factor-vec2(compactOrigin)*factor;
    return clamp(cell,vec2(.5),extent-.5)/extent;
}
vec3 compactRaw(sampler2D image,vec2 p,float factor){
    return texture(image,compactCoord(p,factor)).rgb;
}
vec3 compactSample(sampler2D image,vec2 p,float factor){
    return compactDecode(compactRaw(image,p,factor));
}
in vec2 uv;
flat in ivec3 embeddedBar;
flat in int edgeColorDescriptor; // prior detector profile used for strip colors, 0 for ordinary external
out vec4 color;

vec3 adjusted(vec3 c) {
#ifdef MYVID_NEUTRAL_COLOR
    return clamp(c,0.0,1.0);
#else
    c = (c - 0.5) * contrast + 0.5 + brightness;
    const vec3 luma = vec3(0.2126, 0.7152, 0.0722);
    c = mix(vec3(dot(c,luma)), c, saturation);
    // Rotate chroma about the neutral axis.
    vec3 axis = vec3(0.577350269);
    c = c*cos(hue) + cross(axis,c)*sin(hue) + axis*dot(axis,c)*(1.0-cos(hue));
    return pow(clamp(c,0.0,1.0), vec3(1.0/max(gammaValue,0.01)));
#endif
}
// Native chroma at an already source-oriented normalized coordinate.
vec2 nativeChromaAt(vec2 p){
    return pixelLayout==1?texture(planeUV,p).rg:vec2(texture(planeUV,p).r,texture(planeV,p).r);
}
vec3 sourceComponents(vec2 p) {
    if(flipVideo!=0)p.y=1.0-p.y;
    if(pixelLayout==0) return texture(rgbFrame,sourceRect.xy+p*sourceRect.zw).rgb;
    return vec3(texture(planeY,p).r,nativeChromaAt(p));
}
vec3 sourceVideo(vec2 p) {
    vec3 c=sourceComponents(p);
    return pixelLayout==0?c:yuvMatrix*((c-yuvOffset)*yuvScale);
}
// The renderer writes display-coded SDR RGB after its native YUV affine
// and user adjustments. A uniform linear-RGB scalar preserves display
// chromaticity. Scaling linear RGB by gain^3 scales homogeneous OKLab
// lightness/chroma by gain; apply the display transfer only to ambience,
// never the decoded active picture or raw YUV samples.
vec3 perceptualAmbientGain(vec3 rgb,float gain){
    rgb=clamp(rgb,0.,1.);
    vec3 linear=mix(rgb/12.92,pow((rgb+.055)/1.055,vec3(2.4)),step(vec3(.04045),rgb));
    linear*=gain*gain*gain;
    return mix(linear*12.92,1.055*pow(max(linear,0.),vec3(1./2.4))-.055,step(vec3(.0031308),linear));
}

// Keep the accepted near-edge profile. Broad margins can spend most of
// their last half below visible output codes when gain is cubed in linear
// light. Lift only the late perceptual tail, without adding any RGB/white.
// Both joins are C1. The .18 lift stays below (1-.55)^2=.2025, so the
// derivative never becomes positive, even at maximum broad-margin lift.
float ambientPerceptualFalloff(float t,float extent,float strength){
    float broad=smoothstep(12.,96.,extent);
    float endGain=strength*mix(.90,.35,broad);
    float original=mix(1.,endGain,smoothstep(0.,1.,t));
    return original+.18*(1.-endGain)*broad*smoothstep(.55,1.,t);
}

// Smooth compact biweight cross-section of a radial distance kernel. Physical outward
// distance contributes to sigma and margin gain; paired adjacent tangent
// cells are integrated rather than repeated sparse source impulses.
float radialSigma(float d,float cellPx){
    return clamp(max(d,1.5)/max(cellPx,.0001),.5,6.);
}
float radialWeight(float cell,float center,float sigma){
    // C1 compact support: no nonzero discarded endpoint when
    // floor(center) changes, hence no repeating phase jump. The
    // continuous second moment is support/sqrt(7) ~= .945*sigma.
    float support=min(12.5,2.5*sigma);
    float t=(cell-center)/support;
    float w=max(0.,1.-t*t);
    return w*w;
}
vec2 radialPair(float i,float center,float sigma){
    float a=radialWeight(i,center,sigma),b=radialWeight(i+1.,center,sigma);
    float w=a+b;
    return vec2(i+.5+(w>0.?b/w:0.),w);
}
vec2 tangentAt(bool vertical,float tangent,float normal){
    return vertical?vec2(tangent,normal):vec2(normal,tangent);
}
vec3 radialContentLine(bool vertical,float along,float normal,float d,vec2 fitted,int crop){
    vec2 samples=max(vec2(textureSize(planeY,0)),vec2(1.));
    float full=vertical?samples.x:samples.y;
    float n=max(1.,full-2.*float(crop));
    float normalN=vertical?samples.y:samples.x;
    float sigma=radialSigma(d,(vertical?fitted.x:fitted.y)/full);
    float z=along*n-.5;
    normal=clamp(normal,.5/normalN,1.-.5/normalN);
    vec3 sum=vec3(0.);float total=0.;
    // This direct source path is used only in the small near-edge band
    // or when the optional edge strip is unavailable. RGB and linear
    // chroma segments keep the existing paired sample. Subsampled
    // chroma has a piecewise-linear knot inside some weighted pairs:
    // sample its two luma sites only when that knot is crossed.
    float chromaN=pixelLayout!=0?float(vertical?textureSize(planeUV,0).x:textureSize(planeUV,0).y):0.;
    for(int k=-12;k<=12;k+=2){
        float i=floor(z)+float(k);
        vec2 pair=radialPair(i,z,sigma);
        if(pair.y<=0.)continue;
        vec2 middle=tangentAt(vertical,(float(crop)+clamp(pair.x,.5,n-.5))/full,normal);
        float fraction=clamp(pair.x-i-.5,0.,1.);
        bool split=false;
        vec2 first=vec2(0.),second=vec2(0.);
        if(chromaN>0.&&fraction>0.&&fraction<1.){
            first=tangentAt(vertical,(float(crop)+clamp(i+.5,.5,n-.5))/full,normal);
            second=tangentAt(vertical,(float(crop)+clamp(i+1.5,.5,n-.5))/full,normal);
            if(flipVideo!=0){first.y=1.-first.y;second.y=1.-second.y;}
            float a=(vertical?first.x:first.y)*chromaN-.5;
            float b=(vertical?second.x:second.y)*chromaN-.5;
            split=floor(a)!=floor(b);
        }
        vec3 value;
        if(split){
            if(flipVideo!=0)middle.y=1.-middle.y;
            // One paired luma lookup is still exact across its linear
            // interval. Only the crossed chroma tent needs both sites.
            value=vec3(texture(planeY,middle).r,mix(nativeChromaAt(first),nativeChromaAt(second),fraction));
        }else value=sourceComponents(middle);
        sum+=value*pair.y;total+=pair.y;
    }
    return compactDecode(sum/max(total,.00001));
}
vec3 radialSourceLine(bool vertical,float along,float normal,float d,vec2 fitted){
    return radialContentLine(vertical,along,normal,d,fitted,0);
}
// Exact line bins at a decoder row/column center; a one-pixel impulse
// cannot vanish between sparse spatial downsample taps. RGB sites use
// a bilinear pair. Centered 4:2:0 chroma can have a knot BETWEEN the two
// adjacent luma centers, so their midpoint does not integrate the line.
// Reuse the existing exact native YUV area sum with one-row/column bins.
#ifndef MYVID_AMBIENT_ATLAS_PROGRAM
vec3 exactYuvComponents(ivec2 lo,ivec2 hi);
#endif
vec3 edgeBin(bool vertical,int lo,int hi,int n,float normal){
#ifndef MYVID_AMBIENT_ATLAS_PROGRAM
    if(pixelLayout!=0){
        int normalN=vertical?framePixels.y:framePixels.x;
        int row=clamp(int(floor(normal*float(normalN))),0,normalN-1);
        ivec2 first=vertical?ivec2(lo,row):ivec2(row,lo);
        ivec2 last=vertical?ivec2(hi,row+1):ivec2(row+1,hi);
        return exactYuvComponents(first,last)/max(1.,float(hi-lo));
    }
#endif
    vec3 sum=vec3(0.);
    for(int i=lo;i<hi;i+=2){
        float count=float(min(2,hi-i));
        sum+=sourceComponents(tangentAt(vertical,(float(i)+.5*count)/float(n),normal))*count;
    }
    return sum/max(1.,float(hi-lo));
}
float externalMarginPx(bool vertical){
    vec2 margin=max(videoRect.xy,1.-videoRect.xy-videoRect.zw)*targetPixels;
    return vertical?margin.y:margin.x;
}
int stripCells(bool vertical,vec2 fitted,float extent,int crop){
    int full=vertical?textureSize(planeY,0).x:textureSize(planeY,0).y;
    int tangentN=max(1,full-2*crop);
    float tangentPx=vertical?fitted.x:fitted.y;
    if(crop!=0)tangentPx*=float(tangentN)/float(max(1,full));
    // Capped contiguous support still spans the physical margin at the
    // broadest distance; small displays do not cap sigma prematurely.
    int adaptive=int(clamp(floor(6.*tangentPx/max(extent,1.)+.0001),1.,80.));
    return max(1,min(tangentN,adaptive));
}
// With no retained edge strip the old decoder-texel filter caps its
// support at a few display pixels, even when the margin is hundreds of
// pixels wide. Sample a fixed tangent lattice at the same physical scale
// as the strip instead. Each coarse source site stays stationary; only
// its compact continuous weight changes. This bounded approximation
// needs neither a larger texture nor another pass, and keeps the exact
// native edge in the same narrow transition band as the retained path.
vec3 radialFallbackLine(bool vertical,float along,float normal,float d,vec2 fitted,float extent){
    int n=stripCells(vertical,fitted,extent,0);
    int full=vertical?textureSize(planeY,0).x:textureSize(planeY,0).y;
    if(n>=full)return radialSourceLine(vertical,along,normal,d,fitted);
    float tangentPx=vertical?fitted.x:fitted.y;
    float cellPx=tangentPx/float(n);
    float nearBand=min(8.,cellPx*.25);
    float normalN=float(vertical?textureSize(planeY,0).y:textureSize(planeY,0).x);
    normal=clamp(normal,.5/normalN,1.-.5/normalN);
    float z=along*float(n)-.5;
    float sigma=radialSigma(d,cellPx);
    vec3 sum=vec3(0.);float total=0.;
    // Center the 25 sites on the nearest cell: at a phase rollover
    // the entering/leaving endpoint is exactly 12.5 cells away and
    // has zero compact weight, so no repeated vertical seam can enter.
    float center=floor(z+.5);
    for(int k=-12;k<=12;++k){
        float i=center+float(k);
        float w=radialWeight(i,z,sigma);
        if(w<=0.)continue;
        vec2 p=tangentAt(vertical,clamp(i+.5,.5,float(n)-.5)/float(n),normal);
        sum+=sourceComponents(p)*w;total+=w;
    }
    vec3 diffuse=compactDecode(sum/max(total,.00001));
    if(d<nearBand)diffuse=mix(radialSourceLine(vertical,along,normal,d,fitted),diffuse,smoothstep(0.,nearBand,d));
    return diffuse;
}
vec3 radialContentStrip(bool vertical,int row,float along,float normal,float d,vec2 fitted,float extent,int crop){
    int n=stripCells(vertical,fitted,extent,crop);
    int full=vertical?textureSize(planeY,0).x:textureSize(planeY,0).y;
    float tangentPx=vertical?fitted.x:fitted.y;
    if(crop!=0)tangentPx*=float(max(1,full-2*crop))/float(max(1,full));
    float z=along*float(n)-.5;
    float sigma=radialSigma(d,tangentPx/float(n));
    vec3 sum=vec3(0.);float total=0.;
    for(int k=-12;k<=12;k+=2){
        vec2 pair=radialPair(floor(z)+float(k),z,sigma);
        // The compact kernel has zero weight outside its current radius.
        // Skip inactive strip reads, keeping the original pair order.
        if(pair.y<=0.)continue;
        float at=clamp(pair.x,.5,float(n)-.5);
        vec2 q=vec2((at+2.)/82.,(float(row)+.5)/4.);
        sum+=textureLod(embeddedState,q,0.).rgb*pair.y;total+=pair.y;
    }
    vec3 diffuse=compactDecode(sum/max(total,.00001));
    float nearBand=min(8.,tangentPx/float(n)*.25);
    if(d<nearBand)
        diffuse=mix(radialContentLine(vertical,along,normal,d,fitted,crop),diffuse,smoothstep(0.,nearBand,d));
    return diffuse;
}


vec3 radialEdgeStrip(bool vertical,int row,float along,float normal,float d,vec2 fitted,float extent){
    return radialContentStrip(vertical,row,along,normal,d,fitted,extent,0);
}

#ifndef MYVID_AMBIENT_ATLAS_PROGRAM
// Only exact decoded digital black is eligible for replacement, before
// brightness/gamma/hue. A slightly nonblack subtitle or detail is original.
float ambientContinued(float requested,float cap);
float sourceMagnitude(vec3 c){return max(max(abs(c.r),abs(c.g)),abs(c.b));}
vec2 barCoord(int axis,float along,float depth){
    return axis==0?vec2(along,depth):vec2(depth,along);
}
int barAxisSize(int axis){ivec2 dim=textureSize(planeY,0);return axis==0?dim.y:dim.x;}
// Reuse the exact native component samples classifying each candidate
// row. A nonblack RGB row can still have digital-black Y on both sides
// because the centered 4:2:0 chroma tent crosses the padded border.
bool blackBorderRow(int axis,int depth,int dimension,out bool lumaBlack){
    float at=(float(depth)+.5)/float(dimension);
    bool black=true;lumaBlack=pixelLayout!=0;
    for(int i=0;i<17;++i){
        float along=(float(i)+.5)/17.;
        vec3 a=sourceComponents(barCoord(axis,along,at));
        vec3 b=sourceComponents(barCoord(axis,along,1.-at));
        black=black&&sourceMagnitude(compactDecode(a))<=.0002&&sourceMagnitude(compactDecode(b))<=.0002;
        lumaBlack=lumaBlack&&max(abs(a.r-yuvOffset.x),abs(b.r-yuvOffset.x))*yuvScale.x<=.0002;
        if(!black&&!lumaBlack)return false;
    }
    return black;
}
bool contrastedBorderRow(int axis,int depth,int dimension){
    float at=(float(depth)+.5)/float(dimension);
    int a=0,b=0;
    for(int i=0;i<17;++i){
        float along=(float(i)+.5)/17.;
        if(sourceMagnitude(sourceVideo(barCoord(axis,along,at)))>.08)++a;
        if(sourceMagnitude(sourceVideo(barCoord(axis,along,1.-at)))>.08)++b;
    }
    return a>=12&&b>=12;
}
int embeddedDepth(int axis,out bool chromaOnly){
    chromaOnly=false;
    int dimension=barAxisSize(axis);
    if(dimension<128||dimension>16384)return 0;
    int cap=dimension/4,step=max(1,(cap+31)/32);
    bool lumaBlack=false,hiLumaBlack=false;
    if(!blackBorderRow(axis,0,dimension,lumaBlack))return 0;
    int lo=0,hi=0;
    // Coarse edge search (at most 33 probes), then exact row-center
    // narrowing. Any nonblack sample on either opposite edge stops it.
    for(int i=1;i<=33;++i){
        int row=min(cap,i*step);
        if(!blackBorderRow(axis,row,dimension,lumaBlack)){hi=row;hiLumaBlack=lumaBlack;break;}
        lo=row;if(row==cap)return 0;
    }
    if(hi==0)return 0;
    for(int i=0;i<12&&hi-lo>1;++i){
        int mid=(hi+lo)/2;
        if(blackBorderRow(axis,mid,dimension,lumaBlack))lo=mid;else{hi=mid;hiLumaBlack=lumaBlack;}
    }
    if(hi<max(8,dimension/100)||!contrastedBorderRow(axis,min(hi+2,cap),dimension))return 0;
    // Reject narrow black stripe crossing a dark center or mismatched
    // opposite edges: require contrasting row immediately inside BOTH.
    if(!contrastedBorderRow(axis,dimension/2,dimension))return 0;
    chromaOnly=hiLumaBlack;
    return hi;
}
ivec2 unpackEmbedded(vec4 v){
    ivec4 bytes=ivec4(floor(v*255.+.5));
    return ivec2(bytes.r+256*bytes.g,bytes.b);
}
vec4 nextEmbedded(int axis){
    if(embeddedSuppress!=0)return vec4(0.);
    // Same source upload, changed target: preserve evidence, never vote twice.
    if(embeddedReproject!=0)
        return embeddedPreviousValid!=0?texelFetch(embeddedState,ivec2(axis,0),0):vec4(0.);
    bool chromaOnly=false;
    int depth=embeddedDepth(axis,chromaOnly);
    if(depth==0)return vec4(0);
    vec4 prior=embeddedPreviousValid!=0?texelFetch(embeddedState,ivec2(axis,0),0):vec4(0.);
    ivec2 old=unpackEmbedded(prior);
    bool same=old.x==depth&&((prior.a>.5)==chromaOnly);
    int confidence=same?min(old.y+1,24):1;
    // Alpha is a binary flag, exact in both RGB10_A2 and RGBA8.
    // RGB keeps the existing byte-round-trip depth/confidence contract.
    return vec4(vec3(float(depth%256),float(depth/256),float(confidence))/255.,chromaOnly?1.:0.);
}
// Row zero is current source evidence, independent of viewport margins.
// Row one is the unique PRIOR source profile used for every color row.
// A new proof can only consume those colors if both exact receipts match.
bool embeddedEligible(vec4 state,int threshold){
    ivec2 v=unpackEmbedded(state);
    return v.x>0&&v.y>=threshold;
}
ivec3 previousProfile(out vec4 descriptor){
    descriptor=vec4(0.);
    if(embeddedPreviousValid==0||embeddedSuppress!=0)return ivec3(0);
    vec4 y=texelFetch(embeddedState,ivec2(0,0),0),x=texelFetch(embeddedState,ivec2(1,0),0);
    int threshold=embeddedReproject!=0?24:23;
    bool ybar=embeddedEligible(y,threshold),xbar=embeddedEligible(x,threshold);
    if(ybar==xbar)return ivec3(0);
    descriptor=ybar?y:x;
    return ivec3(ybar?1:2,unpackEmbedded(descriptor).x,descriptor.a>.5?1:0);
}
int colorDepth(ivec3 profile){
    if(profile.x==0)return 0;
    return profile.z!=0?min(profile.y+2,barAxisSize(profile.x-1)/4):profile.y;
}
int tangentCrop(int axis,ivec3 profile){
    return profile.x!=0&&profile.x!=axis+1?colorDepth(profile):0;
}
float edgeExtent(int axis,int depth,vec2 fitted){
    bool vertical=axis==0;
    return (externalEdgeAxis==axis+1?externalMarginPx(vertical):0.)+
           float(depth)/float(max(1,barAxisSize(axis)))*(vertical?fitted.y:fitted.x);
}
vec4 embeddedStrip(ivec2 cell){
    if(cell.x<2&&cell.y==0)return nextEmbedded(cell.x);
    vec4 descriptor;ivec3 profile=previousProfile(descriptor);
    if(cell.x<2)return cell.y==1&&profile.x==cell.x+1?descriptor:vec4(0.);
    int axis=cell.y/2;
    bool baked=profile.x==axis+1,outerMargin=externalEdgeAxis==axis+1;
    if(!baked&&!outerMargin)return vec4(0.);
    int depth=baked?profile.y:0;
    bool persist=false;
    if(embeddedPreviousValid!=0&&embeddedReproject==0){
        vec4 oy=texelFetch(embeddedState,ivec2(0,1),0),ox=texelFetch(embeddedState,ivec2(1,1),0);
        if(profile.x==0)persist=!embeddedEligible(oy,23)&&!embeddedEligible(ox,23);
        else {
            vec4 old=profile.x==1?oy:ox,other=profile.x==1?ox:oy;
            persist=embeddedEligible(old,23)&&!embeddedEligible(other,23)&&
                unpackEmbedded(old).x==profile.y&&((old.a>.5)==(profile.z!=0));
        }
    }
    bool vertical=axis==0;
    int normalN=barAxisSize(axis),tangentN=barAxisSize(1-axis);
    int crop=tangentCrop(axis,profile),contentN=tangentN-2*crop;
    if(normalN<2*depth+1||contentN<1)return vec4(0.);
    vec2 fitted=max(videoRect.zw*targetPixels,vec2(1.));
    float extent=edgeExtent(axis,depth,fitted);
    int n=stripCells(vertical,fitted,extent,crop),i=cell.x-2;
    if(i>=n)return vec4(0.);
    // Sample the contrasting interior row for a chroma-transition border;
    // the tangent crop likewise excludes that transition in orthogonal rows.
    float normal=(float(baked?colorDepth(profile):0)+.5)/float(normalN);
    if((cell.y&1)!=0)normal=1.-normal;
    int lo=crop+i*contentN/n,hi=crop+(i+1)*contentN/n;
    vec3 v=clamp(edgeBin(vertical,lo,hi,tangentN,normal),0.,1.);
    // Stable geometry and decoder epoch allow the same temporal mixture
    // whether or not a popup is visible. Embedded classification retains
    // its immediate rejection and does not blend from a mismatched depth.
    if(persist&&edgeHistoryAlpha<1.){
        vec3 prior=texelFetch(embeddedState,cell,0).rgb;
        vec3 delta=abs(v-prior);
        float change=max(max(delta.r,delta.g),delta.b);
        // A bounded per-cell adaptive rate: fast for a large change,
        // easing into the .20s tail as it settles. No per-pixel power,
        // new buffers, or frame-rate-dependent smoothing of dt itself.
        float rate=mix(edgeHistoryAlpha,max(edgeHistoryAlpha,edgeHistoryFastAlpha),smoothstep(.04,.35,change));
        // Emit exact representable codes rather than depending on the
        // attachment's implementation-dependent rounding of a float blend.
        // If the rounded blend stalls short of the target, move just one
        // code toward it; never overshoot or introduce stationary dither.
        vec3 previousCode=floor(prior*edgeHistoryLevels+.5);
        vec3 targetCode=floor(v*edgeHistoryLevels+.5);
        vec3 nextCode=floor(mix(prior,v,rate)*edgeHistoryLevels+.5);
        vec3 stepCode=previousCode+sign(targetCode-previousCode);
        v=mix(nextCode,stepCode,equal(nextCode,previousCode))/edgeHistoryLevels;
    }else{
        // The reset and steady target use identical explicit quantization.
        v=floor(v*edgeHistoryLevels+.5)/edgeHistoryLevels;
    }
    // Renderable RGB10_A2 keeps normalized 10-bit component codes.
    // The same rule uses 255 levels for the RGBA8 fallback; intentional
    // dither is applied only to the final display-encoded ambient output.
    return vec4(v,1.);
}

// Content geometry is distinct from the fitted raster. Only a unique current
// 24-vote source profile whose exact prior descriptor supplied the strip
// can extend the real edges. Inside the raster, retain every nonblack pixel.
vec2 contentDepth(){
    return embeddedBar.x==1?vec2(0.,float(embeddedBar.y)/float(max(1,barAxisSize(0)))):
                            vec2(float(embeddedBar.y)/float(max(1,barAxisSize(1))),0.);
}
vec3 contentAmbient(vec2 p,int axis){
    vec2 depth=contentDepth(),edge=clamp(p,depth,1.-depth);
    vec2 scale=max(videoRect.zw*targetPixels,vec2(1.));
    vec2 delta=abs(p-edge)*scale;
    vec2 extents=depth*scale;
    if(externalEdgeAxis==1)extents.y+=externalMarginPx(true);
    if(externalEdgeAxis==2)extents.x+=externalMarginPx(false);
    float extent=max(delta.x>0.?extents.x:0.,delta.y>0.?extents.y:0.);
    float t=clamp(max(delta.x/max(extents.x,.0001),delta.y/max(extents.y,.0001)),0.,1.);
    bool vertical=axis==0,baked=embeddedBar.x==axis+1;
    int row=vertical?(p.y<.5?0:1):(p.x<.5?2:3);
    float tangent=vertical?edge.x:edge.y,tangentDepth=vertical?depth.x:depth.y;
    float along=clamp((tangent-tangentDepth)/max(1.-2.*tangentDepth,.0001),0.,1.);
    int normalN=barAxisSize(axis),crop=tangentCrop(axis,embeddedBar);
    float normal=(float(baked?colorDepth(embeddedBar):0)+.5)/float(max(1,normalN));
    if(row==1||row==3)normal=1.-normal;
    float stripExtent=edgeExtent(axis,baked?embeddedBar.y:0,scale);
    float gain=ambientPerceptualFalloff(t,extent,.8);
    return perceptualAmbientGain(adjusted(radialContentStrip(vertical,row,along,normal,length(delta),scale,stripExtent,crop)),gain);
}
bool embeddedColor(vec2 p,vec3 decoded,out vec3 c){
    if(embeddedBar.x==0)return false;
    vec2 depth=contentDepth(),edge=clamp(p,depth,1.-depth);
    if(all(equal(edge,p))||!(sourceMagnitude(decoded)<=.0002))return false;
    c=contentAmbient(p,embeddedBar.x-1);
    return true;
}
#endif

#ifndef MYVID_AMBIENT_ATLAS_PROGRAM
// Integral of one normalized, centered, CLAMP_TO_EDGE chroma tent
// over the luma centers [lo, hi). A 2x2 luma midpoint alone is not
// exact: in 4:2:0 a chroma knot may sit at that midpoint. On even
// dimensions the four possible luma-center contributions are the
// fixed weights .25,.75,.75,.25, with a clamped boundary correction.
// For odd dimensions use the true normalized coordinate model;
// chroma has ceil(luma/2) texels, so at most four contributing luma
// centers (plus one candidate just outside the support) are needed.
float chromaWeight(int k,int lo,int hi,int luma,int chroma){
    if(k<0||k>=chroma)return 0.;
    if(chroma==1)return float(hi-lo);
    if(luma==2*chroma){
        int a=2*k;
        if(lo<=a-1&&a+2<hi)return 2.;
        float w=(lo<=a-1&&a-1<hi?.25:0.)+(lo<=a&&a<hi?.75:0.)
               +(lo<=a+1&&a+1<hi?.75:0.)+(lo<=a+2&&a+2<hi?.25:0.);
        if(k==0&&lo==0)w+=.25;
        if(k==chroma-1&&hi==luma)w+=.25;
        return w;
    }
    float ratio=float(chroma)/float(luma);
    int first=max(lo,int(floor((float(k)-.5)/ratio-.5)));
    float w=0.;
    for(int j=0;j<5;++j){
        int i=first+j;
        if(i>=hi)break;
        float z=clamp((float(i)+.5)*ratio-.5,0.,float(chroma-1));
        w+=max(0.,1.-abs(float(k)-z));
    }
    return w;
}
// R8/RG8 linear sampling may quantize a weighted result back to
// one code before the affine YUV conversion. Exact texel centers avoid
// that loss (the worst measured 8-bit odd bin drifted in Y, U and V).
// For a full luma pair, gather returns four unfiltered texel centers.
// Partial pairs fetch only valid centers. Flip source coordinates rather
// than changing the existing normalized-centered chroma siting.
ivec2 areaTexel(ivec2 p,int height){
    if(flipVideo!=0)p.y=height-1-p.y;
    return p;
}
float areaLuma8(ivec2 p,ivec2 size){
#ifdef MYVID_AREA_GATHER
    if(all(equal(size,ivec2(2)))){
        vec2 at=(vec2(p)+1.)/vec2(framePixels);
        if(flipVideo!=0)at.y=1.-at.y;
        return dot(textureGather(planeY,at),vec4(1.));
    }
#endif
    float sum=0.;
    for(int y=0;y<size.y;++y)for(int x=0;x<size.x;++x)
        sum+=texelFetch(planeY,areaTexel(p+ivec2(x,y),framePixels.y),0).r;
    return sum;
}
vec2 areaChromaTexel8(ivec2 p,int height){
    p=areaTexel(p,height);
    if(pixelLayout==1)return texelFetch(planeUV,p,0).rg;
    return vec2(texelFetch(planeUV,p,0).r,texelFetch(planeV,p,0).r);
}
vec2 areaChroma8(ivec2 p,ivec2 extent,float c,float d,float a,float b){
#ifdef MYVID_AREA_GATHER
    // textureGather returns (x,y+1), (x+1,y+1), (x+1,y), (x,y).
    // The vertical flip reverses logical row weights. The zero weight
    // for an absent neighbor also safely covers the clamped edge.
    vec2 at=(vec2(p)+1.)/vec2(extent);
    if(flipVideo!=0)at.y=1.-at.y;
    vec4 w=flipVideo!=0?vec4(c*a,d*a,d*b,c*b):vec4(c*b,d*b,d*a,c*a);
    vec4 u=textureGather(planeUV,at,0);
    vec4 v=pixelLayout==1?textureGather(planeUV,at,1):textureGather(planeV,at,0);
    return vec2(dot(u,w),dot(v,w));
#else
    // chromaWeight is zero outside either valid dimension. Never fetch
    // an absent odd/singleton neighbor in the texelFetch fallback.
    vec2 sum=vec2(0.);
    if(c>0.&&a>0.)sum+=areaChromaTexel8(p,extent.y)*(c*a);
    if(d>0.&&a>0.)sum+=areaChromaTexel8(p+ivec2(1,0),extent.y)*(d*a);
    if(c>0.&&b>0.)sum+=areaChromaTexel8(p+ivec2(0,1),extent.y)*(c*b);
    if(d>0.&&b>0.)sum+=areaChromaTexel8(p+ivec2(1,1),extent.y)*(d*b);
    return sum;
#endif
}
// YUV conversion is affine before color adjustments: integrate luma
// and chroma independently and transform sums once. Preserve the passed
// normalized-16 P010/planar10 bilinear pairing path. For 8-bit, gather
// or exact texel centers avoid quantized midpoint bias. No extra buffer
// or full-frame pass.

vec3 exactYuvComponents(ivec2 lo,ivec2 hi){
    ivec2 span=hi-lo;
    if(any(lessThanEqual(span,ivec2(0))))return vec3(0.);
    float ySum=0.;
    for(int y=0;y<span.y;y+=2)for(int x=0;x<span.x;x+=2){
        ivec2 size=min(ivec2(2),span-ivec2(x,y));
        ivec2 p=lo+ivec2(x,y);
        if(sourceTenBit==0)ySum+=areaLuma8(p,size);
        else{
            vec2 at=(vec2(p)+.5*vec2(size))/vec2(framePixels);
            if(flipVideo!=0)at.y=1.-at.y;
            ySum+=texture(planeY,at).r*float(size.x*size.y);
        }
    }
    ivec2 chroma=textureSize(planeUV,0);
    vec2 ratio=vec2(chroma)/vec2(framePixels);
    ivec2 first=clamp(ivec2(floor((vec2(lo)+.5)*ratio-.5)),ivec2(0),chroma-1);
    ivec2 last=clamp(ivec2(ceil((vec2(hi)-.5)*ratio-.5)),ivec2(0),chroma-1);
    vec2 uvSum=vec2(0.);
    for(int y=first.y;y<=last.y;y+=2){
        float a=chromaWeight(y,lo.y,hi.y,framePixels.y,chroma.y);
        float b=chromaWeight(y+1,lo.y,hi.y,framePixels.y,chroma.y);
        float wy=a+b;if(wy<=0.)continue;
        float ty=float(y)+.5+b/wy;
        for(int x=first.x;x<=last.x;x+=2){
            float c=chromaWeight(x,lo.x,hi.x,framePixels.x,chroma.x);
            float d=chromaWeight(x+1,lo.x,hi.x,framePixels.x,chroma.x);
            float wx=c+d;if(wx<=0.)continue;
            if(sourceTenBit==0)uvSum+=areaChroma8(ivec2(x,y),chroma,c,d,a,b);
            else{
                vec2 at=vec2(float(x)+.5+d/wx,ty)/vec2(chroma);
                if(flipVideo!=0)at.y=1.-at.y;
                vec2 uv= pixelLayout==1?texture(planeUV,at).rg:vec2(texture(planeUV,at).r,texture(planeV,at).r);
                uvSum+=uv*(wx*wy);
            }
        }
    }
    return vec3(ySum,uvSum);
}
vec3 exactYuvArea(ivec2 lo,ivec2 hi){
    ivec2 span=hi-lo;float count=float(span.x*span.y);
    return yuvMatrix*((exactYuvComponents(lo,hi)-yuvOffset*count)*yuvScale);
}
// Large compact bins use a bounded nine spatial bilinear samples, not
// an unbounded scan of every decoded pixel. Antithetic R2 pairs eliminate
// first-order gradient bias; a static globally indexed phase breaks
// regular grid alignment and remains unchanged across time/crop moves.
// Align each large-axis tap to an interior texel boundary: the native
// bilinear pair covers alternating one-pixel lines rather than picking
// one stripe. No source readback, mipmap or intermediate full image.
vec2 compactTap(ivec2 lo,ivec2 hi,vec2 u){
    vec2 lower=vec2(lo),upper=vec2(hi),span=upper-lower;
    vec2 site=lower+u*span;
    for(int axis=0;axis<2;++axis){
        if(span[axis]<=1.)site[axis]=lower[axis]+.5;
        else site[axis]=clamp(floor(site[axis]+.5),lower[axis]+1.,upper[axis]-1.);
    }
    return site/vec2(framePixels);
}
vec3 compactAreaApprox(ivec2 lo,ivec2 hi,ivec2 cell){
    vec2 lattice=vec2(cell);
    vec2 phase=fract(vec2(dot(lattice,vec2(.754877666,.569840296)),
                          dot(lattice,vec2(.438579,.321979))));
    vec3 sum=sourceComponents(compactTap(lo,hi,vec2(.5)));
    const vec2 r2[4]=vec2[4](vec2(.754877666,.569840296),
        vec2(.509755332,.139680592),vec2(.264632998,.709520888),
        vec2(.019510664,.279361184));
    for(int i=0;i<4;++i){
        vec2 u=fract(r2[i]+phase);
        sum+=sourceComponents(compactTap(lo,hi,u));
        sum+=sourceComponents(compactTap(lo,hi,1.-u));
    }
    return sum/9.;
}
#endif
vec3 softRaw(vec2 p) {
    vec2 halfTexel=backdropTexel*0.5;
    vec3 c=vec3(0);
    // Reference convolution. Used by the tiny phase-grid pass, or directly
    // on devices without a renderable/filterable half-float target.
    for(int y=-1;y<=1;y++) for(int x=-1;x<=1;x++){
        float weight=float((2-abs(x))*(2-abs(y)))/16.0;
        c+=texture(backdrop,clamp(p+vec2(x,y)*backdropTexel*1.5,halfTexel,1.0-halfTexel)).rgb*weight;
    }
    return c;
}
vec3 softLinear(vec2 p) {
#if defined(MYVID_RENDER_PASS) && MYVID_RENDER_PASS == 0
    // Presentation's overlayStrength is positive only with the valid
    // compact history; legacy noncompact blur cannot be sampled here.
    return compactSample(backdrop,p,1.);
#else
    if(compactMode!=0)return compactSample(backdrop,p,1.);
    // The reference convolution is bilinear between successive half-texel
    // boundaries. A 2x grid with a one-texel halo on each side represents
    // it exactly (up to texture precision), reducing 9 visible-pixel
    // fetches to 1. Use the raw history if the optional target is unsupported.
    if(backdropPhase!=0){
        vec2 grid=(2.0*(p/backdropTexel+1.0)+0.5)/vec2(textureSize(backdrop,0));
        return texture(backdrop,grid).rgb;
    }
    return softRaw(p);
#endif
}
vec3 softSample(vec2 p){return adjusted(softLinear(p));}
// Unlike clamping every outward ray to the same edge texel, move the
// diffusion footprint into the video and let it spread in both dimensions
// as the distance grows. The bounded separable binomial kernel is applied
// to the already filtered tiny history, not to source video/decoder planes.
// A broad margin therefore carries wider mixtures of nearby colors, rather
// than scaling the same hue down an entire stripe.
// Preserve the previous footprint exactly through its original cap.
// Beyond it continue with a C1 rational knee, asymptotic to 1.25*cap.
// A distant margin keeps evolving instead of abruptly becoming scalar
// stripes, while filter support remains tightly bounded. Keep the CPU
// coverage envelope in ui/ambient_footprint.hpp in sync.
float ambientContinued(float requested,float cap){
    if(requested<=cap)return requested;
    float extra=.25*cap,over=requested-cap;
    return cap+extra*over/(extra+over);
}
void ambientFootprint(vec2 p,vec2 edge,out vec2 center,out vec2 radius){
    vec2 fitted=max(videoRect.zw*targetPixels,vec2(1.0));
    vec2 outside=(p-edge)*fitted;
    float d=length(outside);
    float shortSide=min(fitted.x,fitted.y);
    float shift=ambientContinued(.65*d,.30*shortSide);
    float spread=ambientContinued(.85*d,.35*shortSide);
    center=edge-outside*(shift/max(d,.00001))/fitted;
    radius=vec2(spread)/fitted;
}
#ifndef MYVID_PRESENTATION_ONLY
vec2 ambientRadius(vec2 cells){return sqrt(vec2(2.6*2.6)+cells*cells*(1.4*1.4));}
// Standard aspect fitting has exactly one margin axis. The normal first
// pass uses source texel centers along the tangent, and atlas rows/columns
// along the normal. The prefilter attachment is idle after history commit.
vec3 diffuseNormal(){
    bool vertical=ambientAxis==1;
    vec2 p=vertical?vec2(uv.x,(uv.y-videoRect.y)/videoRect.w):vec2((uv.x-videoRect.x)/videoRect.z,uv.y);
    vec2 center,radius;ambientFootprint(p,clamp(p,0.,1.),center,radius);
    vec2 cells=radius/backdropTexel,r=ambientRadius(cells),z=center/backdropTexel-.5;
    if(max(cells.x,cells.y)<=1.)return texture(backdrop,center).rgb;
    float rn=vertical?r.y:r.x,zn=vertical?z.y:z.x;
    int lo=int(floor(zn-rn)),hi=int(ceil(zn+rn));
    vec3 c=vec3(0);float total=0.;
    for(int i=lo;i<=hi;i+=2){
        float a=max(0.,1.-abs(float(i)-zn)/rn),b=max(0.,1.-abs(float(i+1)-zn)/rn);
        float w=a+b;if(w<=0.)continue;
        float at=float(i)+.5+b/w;
        vec2 q=vertical?vec2(uv.x,at*backdropTexel.y):vec2(at*backdropTexel.x,uv.y);
        c+=texture(backdrop,q).rgb*w;total+=w;
    }
    return c/max(total,.00001);
}
vec3 diffuseTangent(vec2 center,vec2 r,vec2 z,float spread){
    bool vertical=ambientAxis==1;
    float rt=vertical?r.x:r.y,zt=vertical?z.x:z.y;
    float cells=1./(vertical?backdropTexel.x:backdropTexel.y);
    ivec2 dims=textureSize(ambientScratch,0);
    int lo=int(floor(zt-rt)),hi=int(ceil(zt+rt));
    vec3 c=vec3(0);float total=0.;
    for(int i=lo;i<=hi;i+=2){
        float a=max(0.,1.-abs(float(i)-zt)/rt),b=max(0.,1.-abs(float(i+1)-zt)/rt);
        float w=a+b;if(w<=0.)continue;
        float at=clamp(float(i)+.5+b/w,.5,cells-.5);
        vec2 q=vertical?vec2(at,gl_FragCoord.y):vec2(gl_FragCoord.x,at);
        c+=texture(ambientScratch,q/vec2(dims)).rgb*w;total+=w;
    }
    vec3 blurred=c/max(total,.00001);
    return spread<2.?mix(softRaw(center),blurred,smoothstep(1.,2.,spread)):blurred;
}
// Tiny atlas pass: contiguous triangular weights rather than a sparse
// fixed-tap kernel (which aliases repeated stripes at several radii).
// Pair adjacent texel-centered samples via hardware bilinear interpolation;
// this is exactly the weighted sum of the four underlying taps.
vec3 diffuseAtlas(vec2 p,vec2 edge){
    vec2 center,radius;ambientFootprint(p,edge,center,radius);
    vec2 cells=radius/backdropTexel;
    float spread=max(cells.x,cells.y);
    if(spread<=1.0)return softRaw(center);
    // Add the outward diffusion variance to the original 3x3 soft
    // footprint. Replacing that footprint by a small triangular kernel
    // actually narrows ordinary wide-screen margins.
    vec2 r=ambientRadius(cells),z=center/backdropTexel-.5;
    if(ambientAxis!=0)return diffuseTangent(center,r,z,spread);
    ivec2 lo=ivec2(floor(z-r)),hi=ivec2(ceil(z+r));
    vec3 sum=vec3(0);float total=0.;
    for(int y=lo.y;y<=hi.y;y+=2){
        float a=max(0.,1.-abs(float(y)-z.y)/r.y);
        float b=max(0.,1.-abs(float(y+1)-z.y)/r.y);
        float wy=a+b;if(wy<=0.)continue;
        for(int x=lo.x;x<=hi.x;x+=2){
            float c=max(0.,1.-abs(float(x)-z.x)/r.x);
            float d=max(0.,1.-abs(float(x+1)-z.x)/r.x);
            float wx=c+d;if(wx<=0.)continue;
            vec2 at=(vec2(x,y)+.5+vec2(d/wx,b/wy))*backdropTexel;
            float w=wx*wy;sum+=texture(backdrop,at).rgb*w;total+=w;
        }
    }
    vec3 blurred=sum/max(total,.00001);
    return spread<2.?mix(softRaw(center),blurred,smoothstep(1.,2.,spread)):blurred;
}
#endif
vec3 diffuseAmbient(vec2 p,vec2 edge){
#if !defined(MYVID_RENDER_PASS) || MYVID_RENDER_PASS != 0
    if(ambientHistoryMissing==0&&ambientGridEnabled!=0)
        return adjusted(texture(ambientGrid,videoRect.xy+p*videoRect.zw).rgb);
#endif
    bool vertical=abs(p.y-edge.y)>abs(p.x-edge.x);
    vec2 fitted=max(videoRect.zw*targetPixels,vec2(1.));
    float d=length((p-edge)*fitted);
    float along=vertical?edge.x:edge.y,normal=vertical?edge.y:edge.x;
    // A prior mixed descriptor without matching current evidence cannot
    // supply ordinary raster-edge colors after a contradictory upload.
    if(externalEdgeReady!=0&&edgeColorDescriptor==0){
        int row=vertical?(p.y<.5?0:1):(p.x<.5?2:3);
        return adjusted(radialEdgeStrip(vertical,row,along,normal,d,fitted,externalMarginPx(vertical)));
    }
#if defined(MYVID_RENDER_PASS) && MYVID_RENDER_PASS == 0
    // Native presentation always couples ambientHistoryMissing to
    // compactMode: no history => missing, else compact. Thus the
    // legacy noncompact diffusion branch is unreachable; keep the
    // same radial source fallback after the retained edge route.
    return adjusted(radialFallbackLine(vertical,along,normal,d,fitted,externalMarginPx(vertical)));
#else
    bool reduced=ambientHistoryMissing==0;
    if(!reduced||compactMode!=0)return adjusted(radialFallbackLine(vertical,along,normal,d,fitted,externalMarginPx(vertical)));
    float factor=compactAmbientScene!=0?2.:1.;
    vec2 samples=reduced?(compactMode!=0?vec2(compactGrid)*factor:1./backdropTexel):vec2(textureSize(planeY,0));
    samples=max(samples,vec2(1.));
    float n=vertical?samples.x:samples.y;
    float normalN=vertical?samples.y:samples.x;
    float sigma=radialSigma(d,(vertical?fitted.x:fitted.y)/n);
    float z=along*n-.5;
    normal=clamp(normal,.5/normalN,1.-.5/normalN);
    vec3 sum=vec3(0.);float total=0.;
    for(int k=-12;k<=12;k+=2){
        vec2 pair=radialPair(floor(z)+float(k),z,sigma);
        vec2 q=tangentAt(vertical,clamp(pair.x,.5,n-.5)/n,normal);
        vec3 sampleColor;
        if(compactMode!=0)sampleColor=compactAmbientScene!=0?compactSample(compactScene,q,2.):compactSample(backdrop,q,1.);
        else sampleColor=texture(backdrop,q).rgb;
        sum+=sampleColor*pair.y;total+=pair.y;
    }
    vec3 diffuse=sum/max(total,.00001);
    float nearBand=min(8.,(vertical?fitted.x:fitted.y)/n*.25);
    if(d<nearBand)diffuse=mix(radialSourceLine(vertical,along,vertical?edge.y:edge.x,d,fitted),diffuse,smoothstep(0.,nearBand,d));
    return adjusted(diffuse);
#endif
}
// The Qt panel has an 8 logical-pixel radius. Match it in physical
// framebuffer pixels, including fractional DPR and subpixel edge coverage.
// Never blur a rectangular corner outside the actual rounded panel.
float coverageAt(vec2 at,vec4 rect, float radius) {
    if(any(lessThanEqual(rect.zw,vec2(0)))) return 0.0;
    vec2 halfSize=vec2(rect.zw*targetPixels)*0.5;
    radius=clamp(radius,0.0,min(halfSize.x,halfSize.y));
    vec2 q=abs((at-rect.xy-rect.zw*0.5)*targetPixels)-halfSize+radius;
    float m=max(q.x,q.y);
    if(m>=radius)return 0.0;
    // Straight edges and rectangular strips never need a square root.
    float d=(min(q.x,q.y)<=0.0?m:length(q))-radius;
    // One-sided AA prevents blur from leaking outside the Qt shape.
    return 1.0-smoothstep(-1.0,0.0,d);
}
float rectangularCoverage(vec4 rect,float radius){return coverageAt(uv,rect,radius);}
// Continuous extension of the fitted video edge, without an abrupt
// darkening step. Narrow margins retain color; broad margins fade softly.
// The source feather is outside the fitted image only.
vec3 ambientColor(vec2 p,vec2 edge) {
    if(ambientStrength<=0.0)return vec3(0);
#ifndef MYVID_AMBIENT_ATLAS_PROGRAM
    if(externalEdgeReady!=0&&externalEdgeAxis!=0&&embeddedBar.x!=0)
        return contentAmbient(p,externalEdgeAxis-1);
#endif
    vec2 margin=max(mix(videoRect.xy,1.0-videoRect.xy-videoRect.zw,step(vec2(.5),p)),vec2(.00001));
    vec2 delta=abs(p-edge)*videoRect.zw;
    float t=clamp(max(delta.x/margin.x,delta.y/margin.y),0.0,1.0);
    vec2 dp=delta*targetPixels,mp=margin*targetPixels;
    float extent=max(dp.x>0.0?mp.x:0.0,dp.y>0.0?mp.y:0.0);
    float gain=ambientPerceptualFalloff(t,extent,ambientStrength);
    return perceptualAmbientGain(diffuseAmbient(p,edge),gain);
}
float interleavedNoise(vec2 pixel) {
    return fract(52.9829189*fract(dot(pixel,vec2(0.06711056,0.00583715))));
}
void main() {
#ifndef MYVID_PRESENTATION_ONLY
    if(historyPass==7){color=vec4(diffuseNormal(),1.);return;}
    if(historyPass==6){vec2 p=(uv-videoRect.xy)/videoRect.zw;vec2 edge=clamp(p,0.,1.);color=vec4(diffuseAtlas(p,edge),1.);return;}
#endif
#ifndef MYVID_AMBIENT_ATLAS_PROGRAM
#if !defined(MYVID_RENDER_PASS) || MYVID_RENDER_PASS == 8
    if(historyPass==8){color=embeddedStrip(ivec2(gl_FragCoord.xy));return;}
#endif
#if !defined(MYVID_RENDER_PASS) || MYVID_RENDER_PASS == 2
    if(historyPass==2){
        // Pixel centers correspond to raw-history coordinates -1,-.5,...,
        // width+1. Include the clamped halo so interpolation stays exact.
        vec2 p=((gl_FragCoord.xy-0.5)*0.5-1.0)*backdropTexel;
        color=vec4(softRaw(p),1.0);return;
    }
#endif
#if !defined(MYVID_RENDER_PASS) || MYVID_RENDER_PASS == 3
    if(historyPass==3){
        // Rectangular source bins. Exact small/reference bins, bounded spatial
        // approximation for large compact bins. Partition integer source
        // pixels, including odd dimensions. RGB and luma can use 2x2
        // pairs; subsampled YUV needs its separate chroma tent integral.
        ivec2 cell=ivec2(gl_FragCoord.xy)+(compactMode!=0?compactOrigin*2:ivec2(0));
        ivec2 lo=cell*framePixels/prefilterPixels;
        ivec2 hi=(cell+ivec2(1))*framePixels/prefilterPixels;
        ivec2 span=hi-lo;
        if(compactMode!=0&&any(lessThanEqual(span,ivec2(0)))){
            color=vec4(compactEncode(sourceComponents((vec2(cell)+.5)/vec2(prefilterPixels))),1.);return;
        }
        vec3 acc=vec3(0);
        // Exact compact bins cover at most 8x8 source samples. Larger
        // footprints use a fixed nine bilinear taps (native Y/UV or RGB).
        // Historical noncompact area reference remains exact.
        if(compactMode!=0&&any(greaterThan(span,ivec2(8))))
            acc=compactAreaApprox(lo,hi,cell)*float(span.x*span.y);
        else if(pixelLayout!=0)acc=compactMode!=0?exactYuvComponents(lo,hi):exactYuvArea(lo,hi);
        else for(int y=0;y<span.y;y+=2)for(int x=0;x<span.x;x+=2){
            ivec2 pairSize=min(ivec2(2),span-ivec2(x,y));
            vec2 at=(vec2(lo+ivec2(x,y))+.5*vec2(pairSize))/vec2(framePixels);
            acc+=sourceVideo(at)*float(pairSize.x*pairSize.y);
        }
        if(compactMode!=0){
            vec3 v=compactEncode(acc/max(1.,float(span.x*span.y)));
            // Stationary achromatic rounding, only RGBA8 fallback.
            if(compactPacked==0){float n=fract(52.9829189*fract(dot(floor(gl_FragCoord.xy)+vec2(compactOrigin*2),vec2(.06711056,.00583715))));v=floor(v*255.+n)/255.;}
            color=vec4(v,1.);return;
        }
        ivec2 maxBin=(framePixels+prefilterPixels-ivec2(1))/prefilterPixels;
        float norm=float(maxBin.x*maxBin.y);
        // Preserve area weights through the second bilinear stage.
        color=vec4(acc/norm,float(span.x*span.y)/norm);return;
    }
#endif
#if !defined(MYVID_RENDER_PASS) || MYVID_RENDER_PASS == 1
    if(historyPass==1&&compactMode!=0){
        ivec2 local=ivec2(gl_FragCoord.xy),cell=local+compactOrigin;
        vec3 sum=vec3(0);float total=0.;
        if(compactOverlay!=0){
            // MyWM 10 symmetric taps, 88 non-corner pairs, one 2-D
            // output draw, no intermediate global render target.
            const float weights[5]=float[5](.1955888843,.1523247763,.0923896470,.0436417791,.0160549133);
            vec2 sourceCenter=2.*vec2(cell)+1.;
            for(int y=-5;y<5;++y)for(int x=-5;x<5;++x){
                int ax=abs(2*x+1),ay=abs(2*y+1);
                if(ax+ay>=16)continue;
                float w=weights[(ax-1)/2]*weights[(ay-1)/2];
                // Scene samples are centered, clamped to full-source
                // half texels before cropping; padding protects visible regions.
                vec2 p=(sourceCenter+vec2(2*x+1,2*y+1))/vec2(compactGrid*2);
                sum+=compactRaw(compactScene,p,2.)*w;total+=w;
            }
        }else{
            // Exact weighted reduction of 2x2 integer source bins.
            for(int y=0;y<2;++y)for(int x=0;x<2;++x){
                ivec2 c=cell*2+ivec2(x,y),lo=c*framePixels/prefilterPixels,hi=(c+ivec2(1))*framePixels/prefilterPixels;
                float w=float((hi.x-lo.x)*(hi.y-lo.y));
                sum+=compactRaw(compactScene,(vec2(c)+.5)/vec2(prefilterPixels),2.)*w;total+=w;
            }
        }
        vec3 v=compactEncode(sum/max(total,.00001));
        if(compactPacked==0){float n=fract(52.9829189*fract(dot(vec2(cell),vec2(.06711056,.00583715))));v=floor(v*255.+n)/255.;}
        color=vec4(v,historyAlpha);return;
    }
    if(historyPass==1){
        vec3 result=vec3(0);
        if(prefilterEnabled!=0){
            vec4 sum=vec4(0);
            vec2 base=6.0*floor(gl_FragCoord.xy);
            for(int y=0;y<3;y++)for(int x=0;x<3;x++){
                vec2 at=(base+vec2(2*x+1,2*y+1))/vec2(prefilterPixels);
                sum+=texture(backdrop,at);
            }
            result=sum.rgb/max(sum.a,0.00001);
        }else{
            // Bounded fallback if a half-float source-prefilter cannot
            // be allocated. Also sufficient for one-shot MPRIS artwork.
            for(int y=0;y<6;y++)for(int x=0;x<6;x++){
                vec2 at=clamp(uv+(vec2(x,y)+.5-3.0)*backdropTexel/6.0,vec2(0),vec2(1));
                result+=sourceVideo(at);
            }
            result/=36.0;
        }
        color=vec4(result,historyAlpha);return;
    }
#endif
#if !defined(MYVID_RENDER_PASS) || MYVID_RENDER_PASS == 0
    vec2 p=(uv-videoRect.xy)/videoRect.zw;
    vec2 edge=clamp(p,0.0,1.0);
    bool inside=all(equal(p,edge));
    bool embeddedFilled=false;
    float coverage=0.0;
    if(overlayStrength>0.0) {
        coverage=max(max(rectangularCoverage(overlayRect,overlayRadiusPx),
                         rectangularCoverage(tooltipRect,overlayRadiusPx)),
                     max(rectangularCoverage(stripRect,0.0),rectangularCoverage(osdRect,overlayRadiusPx)));
        if(popupCount>1)coverage=max(coverage,rectangularCoverage(nestedOverlay1,overlayRadiusPx));
        if(popupCount>2)coverage=max(coverage,rectangularCoverage(nestedOverlay2,overlayRadiusPx));
        if(popupCount>3)coverage=max(coverage,rectangularCoverage(nestedOverlay3,overlayRadiusPx));
        coverage*=overlayStrength;
    }
    vec3 c;
    vec3 soft=vec3(0.);
    if(coverage>0.)soft=softSample(edge);
    if(coverage>=1.)c=soft;
    else {
            if(inside){
                // Classify unadjusted decoder samples once. Brightness and
                // gamma must never change which border pixels are eligible.
                vec3 decoded=sourceVideo(p),ec;
                embeddedFilled=embeddedColor(p,decoded,ec);
                c=embeddedFilled?ec:adjusted(decoded);
                // Bitmap subtitles are part of the scene beneath the panel,
                // including its AA fringe. Never paint them sharply over blur.
                if(subtitleVisible!=0){
                    vec2 cue=(vec2(p.x,1.0-p.y)-subtitleRect.xy)/subtitleRect.zw;
                    if(all(greaterThanEqual(cue,vec2(0)))&&all(lessThanEqual(cue,vec2(1)))){
                        vec4 sub=texture(bitmapSubtitle,cue);
                        if(sub.a>0.)embeddedFilled=false;
                        c=mix(c,sub.rgb,sub.a);
                    }
                }
            }else{
                c=ambientColor(p,edge);
#ifndef MYVID_RENDER_PASS
                if(preserveMargins!=0)c=max(c,texture(rgbFrame,uv).rgb);
#endif
            }
        if(coverage>0.)c=mix(c,soft,coverage);
    }
    // Stationary achromatic screen-space dither. Dark gradients and tinted overlays need more than the
    // half-LSB used for ordinary video: subsequent Qt tint compositing
    // attenuates the underlying signal. Fade into true black, no color noise.
    vec2 pixel=floor(gl_FragCoord.xy);
    // Match MyWM's stationary, scalar interleaved gradient dither.
    // Precompensate the .42 video contribution through the theme frost tint.
    float random=interleavedNoise(pixel);
    float q=max(outputQuantization,1.0/1023.0);
    // Quantize the unobstructed ambient margin with stationary stochastic
    // rounding. A fractional output code f is represented by the upper
    // adjacent code on f of the pixels and the lower code elsewhere. In
    // particular, the former blackGate compressed the dither span to
    // <1 LSB in dark gradients, leaving long perfectly flat code bands.
    // Exact black remains exact, and each RGB channel shares one threshold.
    // Keep the movie and Qt-composited overlays on their existing path.
    if(((!inside&&ambientStrength>0.0)||embeddedFilled)&&coverage<=0.0){
        color=vec4(clamp(floor(clamp(c,0.0,1.0)/q+random)*q,0.0,1.0),1.0);
        return;
    }
    float noise=random-0.5;
    float amplitude=mix(inside?0.75:1.5,1.5/0.42,coverage);
    float blackGate=smoothstep(0.0,4.0*q,max(max(c.r,c.g),c.b));
    color=vec4(clamp(c+noise*amplitude*q*blackGate,0.0,1.0),1.0);
#endif
#endif
}
