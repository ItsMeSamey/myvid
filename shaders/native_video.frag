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
// Small per-layer transparent UI crops, not a full-window texture.
#ifdef GL_ES
precision highp sampler2DArray;
#endif
uniform sampler2DArray stackUi;
uniform sampler2D stackResult;
uniform int stackEnabled,stackTarget;
uniform vec4 stackBounds[9],stackCrops[8],stackTiles[8],stackResults[9],stackAtlasTiles[9];
uniform vec4 stackFilterTile;
uniform vec2 stackFilterStep,stackKernel[13];
uniform int stackKernelCount;
uniform vec4 stackTargetRect;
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
uniform int historyPass; // 0 presentation, 1 history, 2 phase, 3 prefilter, 4 composite tile, 5 Gaussian axis, 6 ambient diffusion atlas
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
uniform float overlayStrength;
in vec2 uv;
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
vec3 sourceVideo(vec2 p) {
    if(flipVideo!=0)p.y=1.0-p.y;
    if(pixelLayout==0) return texture(rgbFrame,sourceRect.xy+p*sourceRect.zw).rgb;
    vec2 chroma = pixelLayout==1 ? texture(planeUV,p).rg : vec2(texture(planeUV,p).r,texture(planeV,p).r);
    return yuvMatrix*((vec3(texture(planeY,p).r,chroma)-yuvOffset)*yuvScale);
}
vec3 video(vec2 p) { return adjusted(sourceVideo(p)); }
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

vec3 exactYuvArea(ivec2 lo,ivec2 hi){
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
    float count=float(span.x*span.y);
    return yuvMatrix*((vec3(ySum,uvSum)-yuvOffset*count)*yuvScale);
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
    // The reference convolution is bilinear between successive half-texel
    // boundaries. A 2x grid with a one-texel halo on each side represents
    // it exactly (up to texture precision), reducing 9 visible-pixel
    // fetches to 1. Use the raw history if the optional target is unsupported.
    if(backdropPhase!=0){
        vec2 grid=(2.0*(p/backdropTexel+1.0)+0.5)/vec2(textureSize(backdrop,0));
        return texture(backdrop,grid).rgb;
    }
    return softRaw(p);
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
    if(ambientHistoryMissing==0&&ambientGridEnabled!=0)
        return adjusted(texture(ambientGrid,videoRect.xy+p*videoRect.zw).rgb);
    // Renderable/filterable half-float is optional on some ES drivers.
    // Keep an allocation-free, bounded direct kernel as a fallback.
    vec2 center,radius;ambientFootprint(p,edge,center,radius);
    // Normal presentation never selects the overlay-phase texture when
    // an ambient margin exists. Sample raw history with the same 9-fetch
    // budget as the old reference blur, rather than nesting convolutions.
    radius=sqrt(radius*radius*1.4*1.4+backdropTexel*backdropTexel*2.25);
    vec3 c=vec3(0);vec2 halfTexel=backdropTexel*.5;
    if(ambientHistoryMissing!=0){
        for(int y=-1;y<=1;++y)for(int x=-1;x<=1;++x){
            vec2 q=clamp(center+vec2(x,y)*radius,halfTexel,1.0-halfTexel);
            c+=sourceVideo(q)*float((2-abs(x))*(2-abs(y)))/16.;
        }
    }else for(int y=-1;y<=1;++y)for(int x=-1;x<=1;++x){
        vec2 q=clamp(center+vec2(x,y)*radius,halfTexel,1.0-halfTexel);
        c+=texture(backdrop,q).rgb*float((2-abs(x))*(2-abs(y)))/16.;
    }
    return adjusted(c);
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
    vec2 margin=max(mix(videoRect.xy,1.0-videoRect.xy-videoRect.zw,step(vec2(.5),p)),vec2(.00001));
    vec2 delta=abs(p-edge)*videoRect.zw;
    float t=clamp(max(delta.x/margin.x,delta.y/margin.y),0.0,1.0);
    vec2 dp=delta*targetPixels,mp=margin*targetPixels;
    float extent=max(dp.x>0.0?mp.x:0.0,dp.y>0.0?mp.y:0.0);
    float floorGain=mix(.90,.35,smoothstep(12.0,96.0,extent));
    float gain=mix(1.0,ambientStrength*floorGain,smoothstep(0.0,1.0,t));
    vec3 c=diffuseAmbient(p,edge)*gain;
    float d=length(dp);
    float feather=clamp(extent*.5,2.5,24.0);
    if(d<feather)c=mix(video(edge),c,smoothstep(0.0,feather,d));
    return c;
}
// Compose lower layers at the same registered screen coordinate. Each UI
// crop is premultiplied in the same encoded color space as Qt's painter;
// blur this composite, never blend independently blurred UI and video.
vec3 stackSample(vec2 at){
    vec2 p=(at-videoRect.xy)/videoRect.zw;
    vec2 edge=clamp(p,0.0,1.0);
    vec2 halfTexel=backdropTexel*0.5;
    vec3 c=adjusted(texture(backdrop,clamp(edge,halfTexel,1.0-halfTexel)).rgb);
    if(any(notEqual(p,edge)))c=ambientColor(p,edge);
    if(subtitleVisible!=0&&all(equal(p,edge))){
        vec2 cue=(vec2(p.x,1.0-p.y)-subtitleRect.xy)/subtitleRect.zw;
        if(all(greaterThanEqual(cue,vec2(0)))&&all(lessThanEqual(cue,vec2(1)))){vec4 sub=texture(bitmapSubtitle,cue);c=mix(c,sub.rgb,sub.a);}
    }
    for(int i=0;i<8;i++){
        if(i>=stackTarget)break;
        vec4 r=stackCrops[i],tile=stackTiles[i];
        if(r.z<=0.0||r.w<=0.0)continue;
        vec2 q=(vec2(at.x,1.0-at.y)-r.xy)/r.zw;
        if(any(lessThan(q,vec2(0)))||any(greaterThan(q,vec2(1))))continue;
        vec2 dim=vec2(textureSize(stackUi,0).xy);
        vec2 coord=clamp(q*tile.xy,vec2(.5),tile.xy-vec2(.5))/dim;
        vec4 u=texture(stackUi,vec3(coord,tile.z));
        c=u.rgb+c*(1.0-u.a);
    }
    return c;
}
vec3 stackFiltered(){
    vec2 texel=1.0/vec2(textureSize(stackResult,0));
    vec2 lo=stackFilterTile.xy+.5*texel,hi=stackFilterTile.xy+stackFilterTile.zw-.5*texel;
    vec2 at=gl_FragCoord.xy*texel;
    vec3 sum=texture(stackResult,clamp(at,lo,hi)).rgb*stackKernel[0].y;
    for(int i=1;i<13;++i){
        if(i>=stackKernelCount)break;
        vec2 d=stackFilterStep*stackKernel[i].x;
        sum+=(texture(stackResult,clamp(at-d,lo,hi)).rgb+
              texture(stackResult,clamp(at+d,lo,hi)).rgb)*stackKernel[i].y;
    }
    return sum;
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
    if(historyPass==4){color=vec4(stackSample(stackTargetRect.xy+uv*stackTargetRect.zw),1);return;}
    if(historyPass==5){color=vec4(stackFiltered(),1);return;}
    if(historyPass==2){
        // Pixel centers correspond to raw-history coordinates -1,-.5,...,
        // width+1. Include the clamped halo so interpolation stays exact.
        vec2 p=((gl_FragCoord.xy-0.5)*0.5-1.0)*backdropTexel;
        color=vec4(softRaw(p),1.0);return;
    }
    if(historyPass==3){
        // Exact rectangular area integration. Partition integer source
        // pixels, including odd dimensions. RGB and luma can use 2x2
        // pairs; subsampled YUV needs its separate chroma tent integral.
        ivec2 cell=ivec2(gl_FragCoord.xy);
        ivec2 lo=cell*framePixels/prefilterPixels;
        ivec2 hi=(cell+ivec2(1))*framePixels/prefilterPixels;
        ivec2 span=hi-lo;
        vec3 acc=vec3(0);
        if(pixelLayout!=0)acc=exactYuvArea(lo,hi);
        else for(int y=0;y<span.y;y+=2)for(int x=0;x<span.x;x+=2){
            ivec2 pairSize=min(ivec2(2),span-ivec2(x,y));
            vec2 at=(vec2(lo+ivec2(x,y))+.5*vec2(pairSize))/vec2(framePixels);
            acc+=sourceVideo(at)*float(pairSize.x*pairSize.y);
        }
        ivec2 maxBin=(framePixels+prefilterPixels-ivec2(1))/prefilterPixels;
        float norm=float(maxBin.x*maxBin.y);
        // Preserve area weights through the second bilinear stage.
        color=vec4(acc/norm,float(span.x*span.y)/norm);return;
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
    vec2 p=(uv-videoRect.xy)/videoRect.zw;
    vec2 edge=clamp(p,0.0,1.0);
    bool inside=all(equal(p,edge));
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
    int top=-1;float topCoverage=0.0;
    if(stackEnabled!=0&&coverage>0.0){
        for(int i=8;i>=2;i--){float hit=rectangularCoverage(stackBounds[i],i==2?0.0:overlayRadiusPx);if(hit<=0.0)continue;
            if(stackResults[i].z>0.0){top=i;topCoverage=hit;}break;}
    }
    bool composed=top>=0;
    vec3 c,compositeColor=vec3(0.0);
    if(composed){
        vec4 tile=stackResults[top],pad=stackAtlasTiles[top];
        vec2 at=(uv-stackBounds[top].xy)/stackBounds[top].zw;
        vec2 texel=.5/vec2(textureSize(stackResult,0));
        compositeColor=texture(stackResult,clamp(tile.xy+at*tile.zw,pad.xy+texel,pad.xy+pad.zw-texel)).rgb;
    }
    if(topCoverage>=1.0)c=compositeColor;
    else {
        vec3 soft=vec3(0.0);
        if(coverage>0.0)soft=softSample(edge);
        if(!composed&&coverage>=1.0)c=soft;
        else {
            if(inside){
                c=video(p);
                // Bitmap subtitles are part of the scene beneath the panel,
                // including its AA fringe. Never paint them sharply over blur.
                if(subtitleVisible!=0){
                    vec2 cue=(vec2(p.x,1.0-p.y)-subtitleRect.xy)/subtitleRect.zw;
                    if(all(greaterThanEqual(cue,vec2(0)))&&all(lessThanEqual(cue,vec2(1)))){
                        vec4 sub=texture(bitmapSubtitle,cue);
                        c=mix(c,sub.rgb,sub.a);
                    }
                }
            }else{
                c=ambientColor(p,edge);
                if(preserveMargins!=0)c=max(c,texture(rgbFrame,uv).rgb);
            }
            if(composed){float lower=0.0;for(int j=2;j<top;j++)lower=max(lower,rectangularCoverage(stackBounds[j],j==2?0.0:overlayRadiusPx));c=mix(mix(c,soft,lower),compositeColor,topCoverage);}
            else if(coverage>0.0)c=mix(c,soft,coverage);
        }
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
    if(!inside&&coverage<=0.0&&ambientStrength>0.0){
        color=vec4(clamp(floor(clamp(c,0.0,1.0)/q+random)*q,0.0,1.0),1.0);
        return;
    }
    float noise=random-0.5;
    float amplitude=mix(inside?0.75:1.5,1.5/0.42,coverage);
    float blackGate=smoothstep(0.0,4.0*q,max(max(c.r,c.g),c.b));
    color=vec4(clamp(c+noise*amplitude*q*blackGate,0.0,1.0),1.0);
#endif
}
