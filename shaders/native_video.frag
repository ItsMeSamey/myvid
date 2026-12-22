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
uniform vec4 stripRect;
uniform vec4 sourceRect;
uniform int historyPass;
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
    c = (c - 0.5) * contrast + 0.5 + brightness;
    const vec3 luma = vec3(0.2126, 0.7152, 0.0722);
    c = mix(vec3(dot(c,luma)), c, saturation);
    // Rotate chroma about the neutral axis.
    vec3 axis = vec3(0.577350269);
    c = c*cos(hue) + cross(axis,c)*sin(hue) + axis*dot(axis,c)*(1.0-cos(hue));
    return pow(clamp(c,0.0,1.0), vec3(1.0/max(gammaValue,0.01)));
}
vec3 sourceVideo(vec2 p) {
    if(flipVideo!=0)p.y=1.0-p.y;
    if(pixelLayout==0) return texture(rgbFrame,sourceRect.xy+p*sourceRect.zw).rgb;
    vec2 chroma = pixelLayout==1 ? texture(planeUV,p).rg : vec2(texture(planeUV,p).r,texture(planeV,p).r);
    return yuvMatrix*((vec3(texture(planeY,p).r,chroma)-yuvOffset)*yuvScale);
}
vec3 video(vec2 p) { return adjusted(sourceVideo(p)); }
vec3 softSample(vec2 p) {
    vec2 halfTexel=backdropTexel*0.5;
    vec3 c=vec3(0);
    // A wider separable-style nine tap kernel on the tiny history, no new buffer.
    for(int y=-1;y<=1;y++) for(int x=-1;x<=1;x++){
        float weight=float((2-abs(x))*(2-abs(y)))/16.0;
        c+=texture(backdrop,clamp(p+vec2(x,y)*backdropTexel*1.5,halfTexel,1.0-halfTexel)).rgb*weight;
    }
    return adjusted(c);
}
void main() {
    if(historyPass!=0){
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
    vec3 c;
    if(inside) c=video(p);
    else {
        vec2 margin=max(mix(videoRect.xy,1.0-videoRect.xy-videoRect.zw,step(vec2(0.5),p)),vec2(0.00001));
        vec2 distance=abs(p-edge)*videoRect.zw/margin;
        float falloff=1.0-smoothstep(0.0,1.0,max(distance.x,distance.y));
        c=softSample(edge)*ambientStrength*falloff*falloff;
        if(preserveMargins!=0)c=max(c,texture(rgbFrame,uv).rgb);
    }
    vec2 o=(uv-overlayRect.xy)/max(overlayRect.zw,vec2(0.00001));
    vec2 st=(uv-stripRect.xy)/max(stripRect.zw,vec2(0.00001));
    if(overlayStrength>0.0 && ((all(greaterThan(overlayRect.zw,vec2(0))) && all(greaterThanEqual(o,vec2(0))) && all(lessThanEqual(o,vec2(1)))) || (all(greaterThan(stripRect.zw,vec2(0))) && all(greaterThanEqual(st,vec2(0))) && all(lessThanEqual(st,vec2(1))))))
        c=mix(c,softSample(edge),overlayStrength);
    if(inside && subtitleVisible!=0){
        vec2 cue=(vec2(p.x,1.0-p.y)-subtitleRect.xy)/subtitleRect.zw;
        if(all(greaterThanEqual(cue,vec2(0))) && all(lessThanEqual(cue,vec2(1)))){
            vec4 sub=texture(bitmapSubtitle,cue);
            c=mix(c,sub.rgb,sub.a);
        }
    }
    float noise=fract(52.9829189*fract(dot(gl_FragCoord.xy,vec2(0.06711056,0.00583715))))-0.5;
    color=vec4(clamp(c+noise/255.0,0.0,1.0),1.0);
}
