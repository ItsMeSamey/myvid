#version 330 core
// One destination pass: sample native YUV planes or RGB, apply adjustments,
// then blend the small shared effect texture. No intermediate effect image.
uniform sampler2D planeY;
uniform sampler2D planeUV;
uniform sampler2D planeV;
uniform sampler2D rgbFrame;
uniform sampler2D backdrop;
uniform sampler2D bitmapSubtitle;
uniform int subtitleVisible;
uniform vec4 subtitleRect; // top-left in fitted video coordinates
uniform int flipVideo;
uniform int pixelLayout; // 0 RGB, 1 NV12/P010, 2 planar YUV
uniform mat3 yuvMatrix;
uniform vec3 yuvOffset;
uniform vec3 yuvScale;
uniform vec4 videoRect; // normalized destination x,y,width,height
uniform vec4 overlayRect;
uniform vec4 tooltipRect;
uniform vec4 osdRect;
uniform vec4 stripRect;
uniform vec2 targetPixels;
uniform float overlayRadiusPx;
uniform float outputQuantization;
uniform vec4 sourceRect;
uniform int historyPass; // 0 presentation, 1 raw history, 2 half-texel phase grid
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
float rectangularCoverage(vec4 rect, float radius) {
    if(any(lessThanEqual(rect.zw,vec2(0)))) return 0.0;
    vec2 halfSize=vec2(rect.zw*targetPixels)*0.5;
    radius=clamp(radius,0.0,min(halfSize.x,halfSize.y));
    vec2 q=abs((uv-rect.xy-rect.zw*0.5)*targetPixels)-halfSize+radius;
    float m=max(q.x,q.y);
    if(m>=radius)return 0.0;
    // Straight edges and rectangular strips never need a square root.
    float d=(min(q.x,q.y)<=0.0?m:length(q))-radius;
    // One-sided AA prevents blur from leaking outside the Qt shape.
    return 1.0-smoothstep(-1.0,0.0,d);
}
float interleavedNoise(vec2 pixel) {
    return fract(52.9829189*fract(dot(pixel,vec2(0.06711056,0.00583715))));
}
void main() {
    if(historyPass==2){
        // Pixel centers correspond to raw-history coordinates -1,-.5,...,
        // width+1. Include the clamped halo so interpolation stays exact.
        vec2 p=((gl_FragCoord.xy-0.5)*0.5-1.0)*backdropTexel;
        color=vec4(softRaw(p),1.0);return;
    }
    if(historyPass==1){
        vec3 sum=vec3(0);
        for(int y=-1;y<=1;y++) for(int x=-1;x<=1;x++){
            vec2 p=clamp(uv+vec2(x,y)*backdropTexel*0.4,vec2(0),vec2(1));
            sum+=sourceVideo(p);
        }
        color=vec4(sum/9.0,historyAlpha);return;
    }
    vec2 p=(uv-videoRect.xy)/videoRect.zw;
    vec2 edge=clamp(p,0.0,1.0);
    bool inside=all(equal(p,edge));
    float coverage=0.0;
    if(overlayStrength>0.0) {
        coverage=max(max(rectangularCoverage(overlayRect,overlayRadiusPx),
                         rectangularCoverage(tooltipRect,overlayRadiusPx)),
                     max(rectangularCoverage(stripRect,0.0),rectangularCoverage(osdRect,overlayRadiusPx)))*overlayStrength;
    }
    // Reuse the same tiny-history blur sample for a margin and an overlay.
    vec3 soft=vec3(0.0);
    if((!inside && ambientStrength>0.0) || coverage>0.0) soft=softSample(edge);
    vec3 c;
    if(inside) c=video(p);
    else {
        c=vec3(0.0);
        if(ambientStrength>0.0){
            vec2 margin=max(mix(videoRect.xy,1.0-videoRect.xy-videoRect.zw,step(vec2(0.5),p)),vec2(0.00001));
            vec2 distance=abs(p-edge)*videoRect.zw/margin;
            float falloff=1.0-smoothstep(0.0,1.0,max(distance.x,distance.y));
            c=soft*ambientStrength*falloff*falloff;
        }
        if(preserveMargins!=0)c=max(c,texture(rgbFrame,uv).rgb);
    }
    if(coverage>0.0) c=mix(c,soft,coverage);
    if(inside && subtitleVisible!=0){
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
    float noise=interleavedNoise(pixel)+interleavedNoise(vec2(pixel.y+71.0,-pixel.x+37.0))-1.0;
    float amplitude=max(inside?0.75:2.0,coverage*3.0);
    float q=max(outputQuantization,1.0/1023.0);
    float blackGate=smoothstep(0.0,4.0*q,max(max(c.r,c.g),c.b));
    color=vec4(clamp(c+noise*amplitude*q*blackGate,0.0,1.0),1.0);
}
