#version 330 core
out vec2 uv;
#ifdef GL_ES
precision highp sampler2D;
#endif
uniform sampler2D embeddedState;
uniform int embeddedEnabled;
#ifdef MYVID_RENDER_PASS
const int historyPass=MYVID_RENDER_PASS;
#else
uniform int historyPass;
#endif
// Same integer on every vertex of the single fullscreen triangle.
// No state texture reads in ordinary full-resolution fragments.
flat out ivec3 embeddedBar;
ivec2 decodeEmbedded(vec4 v){
    ivec4 bytes=ivec4(floor(v*255.+.5));
    return ivec2(bytes.r+256*bytes.g,bytes.b);
}
void main(){
    vec2 p=vec2((gl_VertexID<<1)&2,gl_VertexID&2);
    uv=p;
    gl_Position=vec4(p*2.0-1.0,0,1);
    embeddedBar=ivec3(0);
    if(embeddedEnabled!=0&&(historyPass==0||historyPass==4)){
        vec4 ys=texelFetch(embeddedState,ivec2(0,0),0),xs=texelFetch(embeddedState,ivec2(1,0),0);
        ivec2 y=decodeEmbedded(ys),x=decodeEmbedded(xs);
        bool ybar=y.y>=24&&y.x>0,xbar=x.y>=24&&x.x>0;
        if(ybar!=xbar)embeddedBar=ybar?ivec3(1,y.x,ys.a>.5?1:0):ivec3(2,x.x,xs.a>.5?1:0);
    }
}
