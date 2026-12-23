#version 330 core
// One destination pass: sample native YUV planes or RGB, apply adjustments,
// then blend the small shared effect texture. No intermediate effect image.
uniform sampler2D planeY;
uniform sampler2D planeUV;
uniform sampler2D planeV;
uniform sampler2D rgbFrame;
uniform sampler2D backdrop;
uniform sampler2D bitmapSubtitle;
// Small per-layer transparent UI crops, not a full-window texture.
#ifdef GL_ES
precision highp sampler2DArray;
#endif
uniform sampler2DArray stackUi;
uniform sampler2D stackResult;
uniform int stackEnabled,stackTarget;
uniform vec4 stackBounds[9],stackCrops[8],stackTiles[8],stackResults[9];
uniform vec4 stackTargetRect;
uniform int subtitleVisible;
uniform vec4 subtitleRect; // top-left in fitted video coordinates
uniform int flipVideo;
uniform int pixelLayout; // 0 RGB, 1 NV12/P010, 2 planar YUV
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
uniform int historyPass; // 0 presentation, 1 raw history, 2 half-texel phase grid, 3 area prefilter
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
vec3 softSample(vec2 p) {
    // The reference convolution is bilinear between successive half-texel
    // boundaries. A 2x grid with a one-texel halo on each side represents
    // it exactly (up to texture precision), reducing 9 visible-pixel
    // fetches to 1. Use the raw history if the optional target is unsupported.
    if(backdropPhase!=0){
        vec2 grid=(2.0*(p/backdropTexel+1.0)+0.5)/vec2(textureSize(backdrop,0));
        return adjusted(texture(backdrop,grid).rgb);
    }
    return adjusted(softRaw(p));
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
// The blur operates on the premultiplied composite at each sample. Blurring
// layers separately would lose covariance between opacity and video color.
vec3 stackSample(vec2 at){
    vec2 p=(at-videoRect.xy)/videoRect.zw;
    vec2 edge=clamp(p,0.0,1.0);
    vec2 halfTexel=backdropTexel*0.5;
    vec3 c=adjusted(texture(backdrop,clamp(edge,halfTexel,1.0-halfTexel)).rgb);
    if(any(notEqual(p,edge))){
        vec2 margin=max(mix(videoRect.xy,1.0-videoRect.xy-videoRect.zw,step(vec2(.5),p)),vec2(.00001));
        vec2 delta=abs(p-edge)*videoRect.zw;
        float t=clamp(max(delta.x/margin.x,delta.y/margin.y),0.0,1.0);
        vec2 dp=delta*targetPixels,mp=margin*targetPixels;
        float extent=max(dp.x>0.0?mp.x:0.0,dp.y>0.0?mp.y:0.0);
        c*=ambientStrength*mix(1.0,mix(.90,.35,smoothstep(12.0,96.0,extent)),smoothstep(0.0,1.0,t));
    }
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
vec3 stackedBackdrop(vec2 at){
    vec3 sum=vec3(0);
    for(int y=-1;y<=1;y++)for(int x=-1;x<=1;x++){
        float weight=float((2-abs(x))*(2-abs(y)))/16.0;
        vec2 sampleAt=clamp(at+vec2(x,y)*backdropTexel*1.5*videoRect.zw,vec2(0),vec2(1));
        sum+=stackSample(sampleAt)*weight;
    }
    return sum;
}
float interleavedNoise(vec2 pixel) {
    return fract(52.9829189*fract(dot(pixel,vec2(0.06711056,0.00583715))));
}
void main() {
    if(historyPass==4){color=vec4(stackedBackdrop(stackTargetRect.xy+uv*stackTargetRect.zw),1);return;}
    if(historyPass==2){
        // Pixel centers correspond to raw-history coordinates -1,-.5,...,
        // width+1. Include the clamped halo so interpolation stays exact.
        vec2 p=((gl_FragCoord.xy-0.5)*0.5-1.0)*backdropTexel;
        color=vec4(softRaw(p),1.0);return;
    }
    if(historyPass==3){
        // Exact rectangular area integration with 2x2 bilinear pairs.
        // Partition integer source pixels, including odd dimensions.
        ivec2 cell=ivec2(gl_FragCoord.xy);
        ivec2 lo=cell*framePixels/prefilterPixels;
        ivec2 hi=(cell+ivec2(1))*framePixels/prefilterPixels;
        ivec2 span=hi-lo;
        vec3 acc=vec3(0);
        for(int y=0;y<span.y;y+=2)for(int x=0;x<span.x;x+=2){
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
    if(composed){vec4 tile=stackResults[top];vec2 at=(uv-stackBounds[top].xy)/stackBounds[top].zw;vec2 texel=.5/vec2(textureSize(stackResult,0));compositeColor=texture(stackResult,tile.xy+clamp(at*tile.zw,texel,tile.zw-texel)).rgb;}
    if(topCoverage>=1.0)c=compositeColor;
    else {
    // One regular blur read at visible margin/overlay pixels. Fully covered
    // stack pixels never evaluate this path or sample the unblurred source.
    vec3 soft=vec3(0.0);
    if((!inside && ambientStrength>0.0) || coverage>0.0) soft=softSample(edge);
    if(!composed&&coverage>=1.0)c=soft;
    else {
    if(inside) c=video(p);
    else {
        c=vec3(0.0);
        if(ambientStrength>0.0){
            vec2 margin=max(mix(videoRect.xy,1.0-videoRect.xy-videoRect.zw,step(vec2(0.5),p)),vec2(0.00001));
            vec2 delta=abs(p-edge)*videoRect.zw;
            float t=clamp(max(delta.x/margin.x,delta.y/margin.y),0.0,1.0);
            vec2 dp=delta*targetPixels, mp=margin*targetPixels;
            float d=max(dp.x,dp.y);
            float extent=max(dp.x>0.0?mp.x:0.0,dp.y>0.0?mp.y:0.0);
            // Narrow canvas margins clip a visible glow instead of fading
            // prematurely. Larger margins have a longer, gentle falloff.
            float floorGain=mix(0.90,0.35,smoothstep(12.0,96.0,extent));
            c=soft*ambientStrength*mix(1.0,floorGain,smoothstep(0.0,1.0,t));
            // Match the actual adjusted video edge at the fitted boundary,
            // not the potentially dark temporal blur. Only a narrow physical
            // fringe samples the source again, removing the black seam.
            float feather=clamp(extent*0.35,2.5,12.0);
            if(d<feather)c=mix(video(edge),c,smoothstep(0.0,feather,d));
        }
        if(preserveMargins!=0)c=max(c,texture(rgbFrame,uv).rgb);
    }
    if(composed){float lower=0.0;for(int j=2;j<top;j++)lower=max(lower,rectangularCoverage(stackBounds[j],j==2?0.0:overlayRadiusPx));c=mix(mix(c,soft,lower),compositeColor,topCoverage);}
    else if(coverage>0.0)c=mix(c,soft,coverage);
    }
    }
    if(!composed && inside && subtitleVisible!=0){
        vec2 cue=(vec2(p.x,1.0-p.y)-subtitleRect.xy)/subtitleRect.zw;
        if(all(greaterThanEqual(cue,vec2(0))) && all(lessThanEqual(cue,vec2(1)))){
            vec4 sub=texture(bitmapSubtitle,cue);
            c=mix(c,sub.rgb,sub.a);
        }
    }
    // Stable screen-space triangular dither (two decorrelated uniform
    // samples). Dark gradients and tinted overlays need more than the
    // half-LSB used for ordinary video: subsequent Qt tint compositing
    // attenuates the underlying signal. Fade into true black, no color noise.
    vec2 pixel=floor(gl_FragCoord.xy);
    // Match MyWM's stationary, scalar interleaved gradient dither.
    // Precompensate the .42 video contribution through the theme frost tint.
    float noise=interleavedNoise(pixel)-0.5;
    float amplitude=mix(inside?0.75:1.5,1.5/0.42,coverage);
    float q=max(outputQuantization,1.0/1023.0);
    float blackGate=smoothstep(0.0,4.0*q,max(max(c.r,c.g),c.b));
    color=vec4(clamp(c+noise*amplitude*q*blackGate,0.0,1.0),1.0);
}
