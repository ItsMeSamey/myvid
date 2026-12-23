#include <QGuiApplication>
#include <QOffscreenSurface>
#include <QOpenGLContext>
#include <QOpenGLExtraFunctions>
#include <QOpenGLFramebufferObject>
#include <QOpenGLShaderProgram>
#include <QOpenGLVertexArrayObject>
#include <QFile>
#include <QImage>
#include <QVector4D>
#include <QMatrix3x3>
#include <set>
#include <cmath>
#include <cstdio>
#include <cstring>
#include <algorithm>
#include <cstdint>
#include <vector>

static QByteArray readShader(const char* path, bool es){
    QFile f(QString::fromUtf8(path)); if(!f.open(QIODevice::ReadOnly))return {};
    auto s=f.readAll();
    if(es)s.replace("#version 330 core","#version 300 es\nprecision highp float;\nprecision highp int;");
    return s;
}
int main(int argc,char** argv){
    if(argc!=3)return 2;
    QGuiApplication app(argc,argv);
    QSurfaceFormat fmt;
    if(qEnvironmentVariableIsSet("MYVID_SHADER_GLES")){
        fmt.setRenderableType(QSurfaceFormat::OpenGLES);fmt.setVersion(3,0);
    }else{
        fmt.setRenderableType(QSurfaceFormat::OpenGL);
        fmt.setProfile(QSurfaceFormat::CoreProfile);fmt.setVersion(3,3);
    }
    QOpenGLContext ctx;ctx.setFormat(fmt);
    if(!ctx.create())return 3;
    QOffscreenSurface surface;surface.setFormat(ctx.format());surface.create();
    if(!surface.isValid()||!ctx.makeCurrent(&surface))return 4;
    auto gl=ctx.extraFunctions();
    const char* gpu=reinterpret_cast<const char*>(gl->glGetString(GL_RENDERER));
    if(!gpu||!std::strstr(gpu,"llvmpipe")){fprintf(stderr,"Not isolated llvmpipe: %s\n",gpu?gpu:"unknown");return 5;}
    fprintf(stderr,"Shader regression renderer=%s\n",gpu);
    QOpenGLShaderProgram shader;
    if(!shader.addShaderFromSourceCode(QOpenGLShader::Vertex,readShader(argv[1],ctx.isOpenGLES()))||
       !shader.addShaderFromSourceCode(QOpenGLShader::Fragment,readShader(argv[2],ctx.isOpenGLES()))||!shader.link()){
        fprintf(stderr,"%s\n",qPrintable(shader.log()));return 6;
    }
    QOpenGLVertexArrayObject vao;vao.create();
    constexpr int W=640,H=480;
    QOpenGLFramebufferObjectFormat ff;ff.setInternalTextureFormat(GL_RGBA8);
    QOpenGLFramebufferObject fbo(QSize(W,H),ff);if(!fbo.isValid())return 7;
    GLuint tex[2];gl->glGenTextures(2,tex);
    for(int i=0;i<2;i++){
        gl->glBindTexture(GL_TEXTURE_2D,tex[i]);
        gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MIN_FILTER,GL_LINEAR);
        gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MAG_FILTER,GL_LINEAR);
        gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_S,GL_CLAMP_TO_EDGE);
        gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_T,GL_CLAMP_TO_EDGE);
        unsigned char rgba[4]={static_cast<unsigned char>(i?102:204),static_cast<unsigned char>(i?102:204),static_cast<unsigned char>(i?102:204),255};
        gl->glTexImage2D(GL_TEXTURE_2D,0,GL_RGBA8,1,1,0,GL_RGBA,GL_UNSIGNED_BYTE,rgba);
    }
    auto draw=[&](bool popup,float radius,GLuint backdrop=0,QSize rawSize=QSize(1,1),bool phase=false,float gamma=1.f,float hue=0.f){
        fbo.bind();gl->glViewport(0,0,W,H);gl->glDisable(GL_BLEND);gl->glDisable(GL_DITHER);
        shader.bind();shader.setUniformValue("rgbFrame",0);shader.setUniformValue("backdrop",3);
        gl->glActiveTexture(GL_TEXTURE0);gl->glBindTexture(GL_TEXTURE_2D,tex[0]);
        gl->glActiveTexture(GL_TEXTURE3);gl->glBindTexture(GL_TEXTURE_2D,backdrop?backdrop:tex[1]);
        shader.setUniformValue("pixelLayout",0);shader.setUniformValue("historyPass",0);shader.setUniformValue("backdropPhase",phase?1:0);shader.setUniformValue("flipVideo",0);
        shader.setUniformValue("videoRect",QVector4D(0,.2f,1,.6f));shader.setUniformValue("sourceRect",QVector4D(0,0,1,1));
        shader.setUniformValue("overlayRect",popup?QVector4D(240.f/W,190.f/H,160.f/W,100.f/H):QVector4D());
        shader.setUniformValue("stripRect",QVector4D());shader.setUniformValue("targetPixels",QVector2D(W,H));
        shader.setUniformValue("overlayRadiusPx",radius);shader.setUniformValue("outputQuantization",1.f/255.f);
        shader.setUniformValue("backdropTexel",QVector2D(1.f/rawSize.width(),1.f/rawSize.height()));shader.setUniformValue("brightness",0.f);
        shader.setUniformValue("contrast",1.f);shader.setUniformValue("saturation",1.f);shader.setUniformValue("gammaValue",gamma);
        shader.setUniformValue("hue",hue);shader.setUniformValue("ambientStrength",.8f);shader.setUniformValue("overlayStrength",1.f);
        shader.setUniformValue("subtitleVisible",0);shader.setUniformValue("preserveMargins",0);
        vao.bind();gl->glDrawArrays(GL_TRIANGLES,0,3);vao.release();shader.release();
        return fbo.toImage();
    };
    auto plain=draw(false,8),withPopup=draw(true,8),scaled=draw(true,12);
    if(plain.isNull()||withPopup.isNull()||scaled.isNull())return 8;
    auto red=[](const QImage& im,int x,int y){return im.pixelColor(x,H-1-y).red();};
    // True black stays true black. A horizontal iso-luminance row in the
    // ambient must contain several output levels instead of a flat stripe.
    for(int x=0;x<W;x++)if(red(plain,x,0)!=0)return 9;
    std::set<int> levels;double error=0;
    constexpr int y=50;
    double t=(.2-(y+.5)/H)/.2;double fall=1-(t*t*(3-2*t));
    double expected=102*.8*fall*fall;
    for(int x=20;x<W-20;x++){int value=red(plain,x,y);levels.insert(value);error+=value-expected;}
    error/=W-40;
    fprintf(stderr,"ambient levels=%zu mean_quant_error=%.3f expected=%.3f\n",levels.size(),error,expected);
    if(levels.size()<3||std::abs(error)>.2)return 10;
    if(plain!=draw(false,8))return 11; // no temporal flicker
    // Corner pixel centers outside radius behave exactly as no popup, but
    // central pixels use blur. At larger physical radius the same inset
    // moves outside the rounded rectangle, covering high-DPI geometry.
    for(auto point:{QPoint(240,190),QPoint(399,190),QPoint(240,289),QPoint(399,289)})
        if(red(plain,point.x(),point.y())!=red(withPopup,point.x(),point.y()))return 12;
    const int changed=red(plain,320,240)-red(withPopup,320,240);
    if(changed<90)return 13;
    if(red(scaled,241,191)!=red(plain,241,191))return 14;
    int transition=red(plain,244,191)-red(withPopup,244,191);
    fprintf(stderr,"rounded outside unchanged, center delta=%d, edge delta=%d, dpr radius verified\n",changed,transition);
    if(transition<=0||transition>=changed)return 15;
    // Independent CPU convolution at every phase-grid node (including
    // the clamp halo), plus actual full presentation A/B readbacks. Use
    // adversarial high-frequency history and nonuniform, singleton axes.
    int worstPixel=0;double worstNode=0,pxError=0;uint64_t pxSamples=0;
    uint32_t rng=0x12345678;
    auto filterTexture=[&]{
        gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MIN_FILTER,GL_LINEAR);
        gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MAG_FILTER,GL_LINEAR);
        gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_S,GL_CLAMP_TO_EDGE);
        gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_T,GL_CLAMP_TO_EDGE);
    };
    for(auto size:{QSize(80,45),QSize(7,3),QSize(1,5),QSize(7,1),QSize(1,1)}){
        const int w=size.width(),h=size.height(),gw=2*w+5,gh=2*h+5;
        std::vector<uint8_t> raw(w*h*4);
        for(int i=0;i<w*h;i++){
            for(int c=0;c<3;c++){rng=1664525u*rng+1013904223u;raw[4*i+c]=rng>>24;}
            raw[4*i+3]=255;
        }
        gl->glActiveTexture(GL_TEXTURE3);gl->glBindTexture(GL_TEXTURE_2D,tex[1]);filterTexture();
        gl->glTexImage2D(GL_TEXTURE_2D,0,GL_RGBA8,w,h,0,GL_RGBA,GL_UNSIGNED_BYTE,raw.data());
        QOpenGLFramebufferObjectFormat half;half.setInternalTextureFormat(GL_RGBA16F);
        QOpenGLFramebufferObject grid(QSize(gw,gh),half);
        if(!grid.isValid())return 16;
        grid.bind();
        GLint type=0,bits=0;gl->glGetFramebufferAttachmentParameteriv(GL_FRAMEBUFFER,GL_COLOR_ATTACHMENT0,GL_FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE,&type);
        gl->glGetFramebufferAttachmentParameteriv(GL_FRAMEBUFFER,GL_COLOR_ATTACHMENT0,GL_FRAMEBUFFER_ATTACHMENT_RED_SIZE,&bits);
        if(type!=GL_FLOAT||bits!=16)return 17;
        gl->glActiveTexture(GL_TEXTURE3);gl->glBindTexture(GL_TEXTURE_2D,grid.texture());filterTexture();
        gl->glBindTexture(GL_TEXTURE_2D,tex[1]);gl->glViewport(0,0,gw,gh);
        gl->glDisable(GL_BLEND);gl->glDisable(GL_DITHER);
        shader.bind();shader.setUniformValue("historyPass",2);shader.setUniformValue("backdropPhase",0);
        shader.setUniformValue("backdrop",3);shader.setUniformValue("backdropTexel",QVector2D(1.f/w,1.f/h));
        vao.bind();gl->glDrawArrays(GL_TRIANGLES,0,3);vao.release();shader.release();
        std::vector<float> nodes(gw*gh*4);
        gl->glReadPixels(0,0,gw,gh,GL_RGBA,GL_FLOAT,nodes.data());
        if(gl->glGetError()!=GL_NO_ERROR)return 18;
        auto sample=[&](double x,double y,int c){
            x=std::clamp(x-.5,0.,double(w-1));y=std::clamp(y-.5,0.,double(h-1));
            const int i=int(x),j=int(y);const double u=x-i,v=y-j;
            auto t=[&](int a,int b){return raw[(std::min(b,h-1)*w+std::min(a,w-1))*4+c]/255.;};
            return (1-v)*((1-u)*t(i,j)+u*t(i+1,j))+v*((1-u)*t(i,j+1)+u*t(i+1,j+1));
        };
        for(int j=0;j<gh;j++)for(int i=0;i<gw;i++)for(int c=0;c<3;c++){
            double reference=0;
            for(int dy=-1;dy<=1;dy++)for(int dx=-1;dx<=1;dx++)
                reference+=sample(i*.5-1+1.5*dx,j*.5-1+1.5*dy,c)*(2-std::abs(dx))*(2-std::abs(dy))/16.;
            worstNode=std::max(worstNode,std::abs(reference-nodes[(j*gw+i)*4+c]));
        }
        for(float gamma:{1.f,1.5f}){
            const float hue=gamma==1.f?0.f:.3f;
            auto reference=draw(true,8,tex[1],size,false,gamma,hue);
            auto candidate=draw(true,8,grid.texture(),size,true,gamma,hue);
            if(reference.isNull()||candidate.isNull())return 19;
            for(int y=0;y<H;y++)for(int x=0;x<W;x++){
                const QRgb a=reference.pixel(x,y),b=candidate.pixel(x,y);
                for(int e:{std::abs(qRed(a)-qRed(b)),std::abs(qGreen(a)-qGreen(b)),std::abs(qBlue(a)-qBlue(b))}){
                    worstPixel=std::max(worstPixel,e);pxError+=e;++pxSamples;
                }
            }
        }
    }
    fprintf(stderr,"phase grid nodes max error=%.7f; presentation max=%d LSB mean=%.5f LSB (%llu components)\n",worstNode,worstPixel,pxError/pxSamples,static_cast<unsigned long long>(pxSamples));
    // Reference GL_LINEAR itself is quantized; allow at most a small LSB
    // difference for half-float storage and dither in the final display.
    if(worstNode>0.003||worstPixel>3||pxError/pxSamples>.15)return 20;
    gl->glDeleteTextures(2,tex);ctx.doneCurrent();
    return 0;
}
