#include <array>
#include "../ui/ambient_footprint.hpp"
#include <QGuiApplication>
#include <QOffscreenSurface>
#include <QOpenGLContext>
#include <QOpenGLExtraFunctions>
#include <QOpenGLFramebufferObject>
#include <QOpenGLShaderProgram>
#include <QOpenGLVertexArrayObject>
#include <QFile>
#include <QImage>
#include <QVector3D>
#include <QVector4D>
#include <QMatrix3x3>
#include <set>
#include <cmath>
#include <cstdio>
#include <cstring>
#include <algorithm>
#include <cstdint>
#include <vector>
#include <memory>
#include <limits>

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
    shader.bind();shader.setUniformValue("ambientGrid",7);shader.setUniformValue("ambientScratch",8);shader.release();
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
    auto draw=[&](bool popup,float radius,GLuint backdrop=0,QSize rawSize=QSize(1,1),bool phase=false,float gamma=1.f,float hue=0.f,QVector4D fit=QVector4D(0,.2f,1,.6f),float ambient=.8f,bool atlas=false,bool dense=false){
        std::unique_ptr<QOpenGLFramebufferObject> diffusion,scratch;
        if(atlas){
            QOpenGLFramebufferObjectFormat format;format.setInternalTextureFormat(GL_RGBA16F);
            diffusion=std::make_unique<QOpenGLFramebufferObject>(QSize(rawSize.width()*2+5,rawSize.height()*2+5),format);
            if(!diffusion->isValid())return QImage();
            diffusion->bind();gl->glViewport(0,0,diffusion->width(),diffusion->height());gl->glDisable(GL_BLEND);gl->glDisable(GL_DITHER);
            gl->glActiveTexture(GL_TEXTURE7);gl->glBindTexture(GL_TEXTURE_2D,0);
            gl->glActiveTexture(GL_TEXTURE3);gl->glBindTexture(GL_TEXTURE_2D,backdrop?backdrop:tex[1]);
            shader.bind();shader.setUniformValue("backdrop",3);shader.setUniformValue("videoRect",fit);
            shader.setUniformValue("targetPixels",QVector2D(W,H));shader.setUniformValue("backdropTexel",QVector2D(1.f/rawSize.width(),1.f/rawSize.height()));
            int axis=!dense?(fit.y()>0&&fit.x()==0?1:fit.x()>0&&fit.y()==0?2:0):0;
            const QSize intermediate=axis==1?QSize(rawSize.width(),diffusion->height()):QSize(diffusion->width(),rawSize.height());
            if(axis&&(intermediate.width()>rawSize.width()*6||intermediate.height()>rawSize.height()*6))axis=0;
            shader.setUniformValue("ambientAxis",axis);
            vao.bind();
            if(axis){
                scratch=std::make_unique<QOpenGLFramebufferObject>(rawSize*6,format);
                if(!scratch->isValid())return QImage();
                scratch->bind();gl->glViewport(0,0,intermediate.width(),intermediate.height());
                gl->glActiveTexture(GL_TEXTURE8);gl->glBindTexture(GL_TEXTURE_2D,0);
                gl->glActiveTexture(GL_TEXTURE3);gl->glBindTexture(GL_TEXTURE_2D,backdrop?backdrop:tex[1]);
                shader.setUniformValue("historyPass",7);gl->glDrawArrays(GL_TRIANGLES,0,3);
                diffusion->bind();gl->glViewport(0,0,diffusion->width(),diffusion->height());
                gl->glActiveTexture(GL_TEXTURE8);gl->glBindTexture(GL_TEXTURE_2D,scratch->texture());
                gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MIN_FILTER,GL_LINEAR);gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MAG_FILTER,GL_LINEAR);
                gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_S,GL_CLAMP_TO_EDGE);gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_T,GL_CLAMP_TO_EDGE);
            }
            shader.setUniformValue("historyPass",6);gl->glDrawArrays(GL_TRIANGLES,0,3);vao.release();shader.release();
            if(axis){gl->glActiveTexture(GL_TEXTURE8);gl->glBindTexture(GL_TEXTURE_2D,0);}
            gl->glActiveTexture(GL_TEXTURE7);gl->glBindTexture(GL_TEXTURE_2D,diffusion->texture());
            gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MIN_FILTER,GL_LINEAR);gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MAG_FILTER,GL_LINEAR);
            gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_S,GL_CLAMP_TO_EDGE);gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_T,GL_CLAMP_TO_EDGE);
        }
        fbo.bind();gl->glViewport(0,0,W,H);gl->glDisable(GL_BLEND);gl->glDisable(GL_DITHER);
        shader.bind();shader.setUniformValue("rgbFrame",0);shader.setUniformValue("backdrop",3);
        gl->glActiveTexture(GL_TEXTURE0);gl->glBindTexture(GL_TEXTURE_2D,tex[0]);
        gl->glActiveTexture(GL_TEXTURE3);gl->glBindTexture(GL_TEXTURE_2D,backdrop?backdrop:tex[1]);
        shader.setUniformValue("pixelLayout",0);shader.setUniformValue("historyPass",0);
        shader.setUniformValue("backdropPhase",phase?1:0);shader.setUniformValue("ambientGridEnabled",atlas?1:0);shader.setUniformValue("flipVideo",0);
        shader.setUniformValue("videoRect",fit);shader.setUniformValue("sourceRect",QVector4D(0,0,1,1));
        shader.setUniformValue("overlayRect",popup?QVector4D(240.f/W,190.f/H,160.f/W,100.f/H):QVector4D());
        shader.setUniformValue("stripRect",QVector4D());shader.setUniformValue("targetPixels",QVector2D(W,H));
        shader.setUniformValue("overlayRadiusPx",radius);shader.setUniformValue("outputQuantization",1.f/255.f);
        shader.setUniformValue("backdropTexel",QVector2D(1.f/rawSize.width(),1.f/rawSize.height()));shader.setUniformValue("brightness",0.f);
        shader.setUniformValue("contrast",1.f);shader.setUniformValue("saturation",1.f);shader.setUniformValue("gammaValue",gamma);
        shader.setUniformValue("hue",hue);shader.setUniformValue("ambientStrength",ambient);shader.setUniformValue("overlayStrength",1.f);
        shader.setUniformValue("subtitleVisible",0);shader.setUniformValue("preserveMargins",0);
        vao.bind();gl->glDrawArrays(GL_TRIANGLES,0,3);vao.release();shader.release();
        auto result=fbo.toImage();shader.bind();shader.setUniformValue("ambientGridEnabled",0);shader.release();
        if(atlas){gl->glActiveTexture(GL_TEXTURE7);gl->glBindTexture(GL_TEXTURE_2D,0);gl->glActiveTexture(GL_TEXTURE3);}
        return result;
    };
    auto plain=draw(false,8),withPopup=draw(true,8),scaled=draw(true,12);
    if(plain.isNull()||withPopup.isNull()||scaled.isNull())return 8;
    // Identically stacked rounded panels must blur once, not compound
    // attenuation or convolution at their overlap.
    shader.bind();shader.setUniformValue("popupCount",3);
    shader.setUniformValue("nestedOverlay1",QVector4D(240.f/W,190.f/H,160.f/W,100.f/H));
    shader.setUniformValue("nestedOverlay2",QVector4D(240.f/W,190.f/H,160.f/W,100.f/H));shader.release();
    if(draw(true,8)!=withPopup)return 23;
    shader.bind();shader.setUniformValue("popupCount",0);shader.release();
    auto red=[](const QImage& im,int x,int y){return im.pixelColor(x,H-1-y).red();};
    auto perceptualCode=[](double code,double gain){
        const double c=code/255.;
        double l=c<=.04045?c/12.92:std::pow((c+.055)/1.055,2.4);l*=gain*gain*gain;
        return 255.*(l<=.0031308?12.92*l:1.055*std::pow(l,1./2.4)-.055);
    };
    auto smooth=[](double v){v=std::clamp(v,0.,1.);return v*v*(3.-2.*v);};
    auto gainAt=[&](double d,double extent){return 1.+(.8*(.90+(.35-.90)*smooth((extent-12.)/84.))-1.)*smooth(d/extent);};

    // A narrow margin must retain a visible edge-to-canvas glow without a
    // dark seam. Test both directions and full black separately.
    for(int x=0;x<W;x++)if(std::abs(red(plain,x,0)-perceptualCode(102,gainAt(.2*H-.5,.2*H)))>1.1)return 9;
    auto disabled=draw(false,8,0,QSize(1,1),false,1,0,QVector4D(0,.2f,1,.6f),0);
    for(int x=0;x<W;x++)if(red(disabled,x,0)!=0)return 9;
    for(int px:{1,4,12,48,96}){
        auto narrow=draw(false,8,0,QSize(1,1),false,1,0,QVector4D(0,float(px)/H,1,1-2.f*px/H));
        const auto nearExpected=perceptualCode(204.+(102.-204.)*smooth(.5/8.),gainAt(.5,px));
        const auto farExpected=perceptualCode(204.+(102.-204.)*smooth((px-.5)/8.),gainAt(px-.5,px));
        if(std::abs(red(narrow,W/2,px-1)-nearExpected)>1.1||std::abs(red(narrow,W/2,0)-farExpected)>1.1)return 9;
        auto side=draw(false,8,0,QSize(1,1),false,1,0,QVector4D(float(px)/W,0,1-2.f*px/W,1));
        if(std::abs(red(side,px-1,H/2)-nearExpected)>1.1||std::abs(red(side,0,H/2)-farExpected)>1.1)return 9;
    }
    const unsigned char black[]={0,0,0,255};
    for(int i=0;i<2;++i){gl->glBindTexture(GL_TEXTURE_2D,tex[i]);gl->glTexSubImage2D(GL_TEXTURE_2D,0,0,0,1,1,GL_RGBA,GL_UNSIGNED_BYTE,black);}
    auto dark=draw(false,8);for(int x=0;x<W;x++)if(red(dark,x,0)!=0||red(dark,x,H/2)!=0)return 9;
    for(int i=0;i<2;++i){unsigned char pixel[]={static_cast<unsigned char>(i?102:204),static_cast<unsigned char>(i?102:204),static_cast<unsigned char>(i?102:204),255};gl->glBindTexture(GL_TEXTURE_2D,tex[i]);gl->glTexSubImage2D(GL_TEXTURE_2D,0,0,0,1,1,GL_RGBA,GL_UNSIGNED_BYTE,pixel);}
    // A horizontal iso-luminance row must retain several dither levels.
    std::set<int> levels;double error=0;
    constexpr int y=50;
    double t=(.2-(y+.5)/H)/.2;double u=std::clamp((.2*H-12.)/84.,0.,1.);
    double floor=.9+(.35-.9)*(u*u*(3-2*u));
    double expected=perceptualCode(102,1+(.8*floor-1)*(t*t*(3-2*t)));
    for(int x=20;x<W-20;x++){int value=red(plain,x,y);levels.insert(value);error+=value-expected;}
    error/=W-40;
    fprintf(stderr,"ambient levels=%zu mean_quant_error=%.3f expected=%.3f\n",levels.size(),error,expected);
    if(levels.size()<2||std::abs(error)>.2)return 10;
    if(plain!=draw(false,8))return 11; // no temporal flicker
    // Near-black gradients occupy only a handful of output codes.
    // Measuring distinct levels at a bright row does not detect dark
    // plateaus: every fractional row must represent its expected mean
    // and no pixel may leave the two adjacent codes.
    double darkSquared=0,darkMax=0;
    int darkRows=0,darkFlat=0;
    for(bool useAtlas:{false,true})for(int code:{0,1,2,3,4,6,8,12,16}){
        unsigned char pixel[]={static_cast<unsigned char>(code),static_cast<unsigned char>(code),static_cast<unsigned char>(code),255};
        for(int i=0;i<2;++i){
            gl->glBindTexture(GL_TEXTURE_2D,tex[i]);
            gl->glTexSubImage2D(GL_TEXTURE_2D,0,0,0,1,1,GL_RGBA,GL_UNSIGNED_BYTE,pixel);
        }
        const auto image=draw(false,8,0,QSize(1,1),false,1,0,QVector4D(0,.2f,1,.6f),.8f,useAtlas);
        if(image!=draw(false,8,0,QSize(1,1),false,1,0,QVector4D(0,.2f,1,.6f),.8f,useAtlas))return 26;
        const double extent=.2*H;
        auto smooth=[](double d){d=std::clamp(d,0.,1.);return d*d*(3-2*d);};
        for(int row=0;row<int(extent)-1;row++){
            const double d=extent-row-.5;
            const double expected=perceptualCode(code,1+(.8*floor-1)*smooth(d/extent));
            int sum=0,minimum=255,maximum=0;
            for(int x=20;x<W-20;++x){
                QRgb value=image.pixel(x,H-1-row);
                const int r=qRed(value);
                if(qGreen(value)!=r||qBlue(value)!=r||r<std::floor(expected+.00001)||r>std::ceil(expected-.00001))return 27;
                sum+=r;minimum=std::min(minimum,r);maximum=std::max(maximum,r);
            }
            const double mean=double(sum)/(W-40),error=std::abs(mean-expected);
            darkMax=std::max(darkMax,error);darkSquared+=error*error;++darkRows;
            if(std::abs(expected-std::round(expected))>.15&&minimum==maximum)++darkFlat;
        }
    }
    fprintf(stderr,"dark ambient fractional-flat=%d worst row bias=%.5f RMSE=%.5f across %d rows\n",
            darkFlat,darkMax,std::sqrt(darkSquared/darkRows),darkRows);
    if(darkFlat||darkMax>.08||std::sqrt(darkSquared/darkRows)>.04)return 28;
    for(int i=0;i<2;++i){unsigned char pixel[]={static_cast<unsigned char>(i?102:204),static_cast<unsigned char>(i?102:204),static_cast<unsigned char>(i?102:204),255};gl->glBindTexture(GL_TEXTURE_2D,tex[i]);gl->glTexSubImage2D(GL_TEXTURE_2D,0,0,0,1,1,GL_RGBA,GL_UNSIGNED_BYTE,pixel);}
    // Distance-dependent chroma diffusion. A scalar gain applied to one
    // edge sample cannot alter normalized chroma across outward depth;
    // it produces the same vertical rays on equal-luminance colored edges.
    // Check both axes, multiple stripe widths and a diagonal/depth pattern.
    {
        constexpr int N=80,M=60;
        std::vector<unsigned char> raw(N*M*4);
        auto chroma=[](QRgb c){
            return double(qRed(c)-qBlue(c))/std::max(1,qRed(c)+qBlue(c));
        };
        for(bool sideways:{false,true})for(int stripe:{4,7,11})for(bool diagonal:{false,true}){
            for(int y=0;y<M;++y)for(int x=0;x<N;++x){
                int u=sideways?y:x,v=sideways?x:y;
                // Soft colored segments over neutral-ish luminance. The
                // diagonal case varies both axes, not just a fixed edge.
                int phase=u+(diagonal?v/2:0);
                int sign=((phase/stripe)&1)?1:-1;
                auto* c=&raw[(y*N+x)*4];
                c[0]=128+sign*92;c[1]=98+(diagonal?v*30/(sideways?N:M):0);c[2]=128-sign*92;c[3]=255;
            }
            gl->glActiveTexture(GL_TEXTURE3);gl->glBindTexture(GL_TEXTURE_2D,tex[1]);
            gl->glTexImage2D(GL_TEXTURE_2D,0,GL_RGBA8,N,M,0,GL_RGBA,GL_UNSIGNED_BYTE,raw.data());
            const auto fit=sideways?QVector4D(.2f,0,.6f,1):QVector4D(0,.2f,1,.6f);
            auto image=draw(false,8,tex[1],QSize(N,M),false,1,0,fit,.8f,true);
            if(image.isNull())return 38;
            const auto denseImage=draw(false,8,tex[1],QSize(N,M),false,1,0,fit,.8f,true,true);
            int maxDiff=0;double totalDiff=0;
            for(int y=0;y<H;++y)for(int x=0;x<W;++x){
                QRgb a=image.pixel(x,y),b=denseImage.pixel(x,y);
                for(int d:{std::abs(qRed(a)-qRed(b)),std::abs(qGreen(a)-qGreen(b)),std::abs(qBlue(a)-qBlue(b))}){maxDiff=std::max(maxDiff,d);totalDiff+=d;}
            }
            fprintf(stderr,"dense/separable axis=%c stripe=%d diagonal=%d max=%d mean=%.5f LSB\n",sideways?'x':'y',stripe,int(diagonal),maxDiff,totalDiff/(3*W*H));
            if(maxDiff>2||totalDiff/(3*W*H)>.10)return 42;
            const int extent=int(.2*(sideways?W:H)),length=sideways?H:W;
            auto profile=[&](int d,int u){
                return chroma(sideways?image.pixel(extent-1-d,H-1-u):image.pixel(u,H-1-(extent-1-d)));
            };
            double shallow=0,far=0,change=0,gradient=0;int count=0;
            const int near=26,deep=extent-8;
            for(int u=length/8;u<length*7/8;++u){
                double a=profile(near,u),b=profile(deep,u);
                shallow+=a*a;far+=b*b;change+=(a-b)*(a-b);
                // Adjacent outward rows must not jump abruptly.
                for(int d=near;d<deep;++d){double e=profile(d+1,u)-profile(d,u);gradient+=e*e;}
                ++count;
            }
            shallow=std::sqrt(shallow/count);far=std::sqrt(far/count);change=std::sqrt(change/count);
            gradient=std::sqrt(gradient/(count*(deep-near)));
            fprintf(stderr,"ambient diffusion axis=%c stripe=%d diagonal=%d shallow=%.4f far=%.4f depth-change=%.4f depth-step=%.4f\n",sideways?'x':'y',stripe,int(diagonal),shallow,far,change,gradient);
            // Reject scalar same-column rays (change essentially zero).
            // Retain nonzero shallow color and bound deep discontinuity;
            // no arbitrarily large changes to the source edge are needed.
            if(shallow<.05||change<.06||gradient>.12||(!diagonal&&far>shallow*.82))return 38;
            // Fitted movie must remain bit-for-bit unchanged.
            for(int y=H/3;y<H*2/3;y+=7)for(int x=W/3;x<W*2/3;x+=7)
                if(image.pixel(x,y)!=plain.pixel(x,y))return 39;
        }
        // The old dual hard cap makes distal chroma identical after
        // removing brightness, even when source color varies in depth.
        // Preserve the original narrow footprint exactly; then require
        // actual pixels of broad letterbox and pillarbox to evolve after
        // both of the old caps would already have saturated.
        for(double cap:{.30,.35,30.,35.,240.}){
            double previous=0.;
            for(double f:{0.,.1,.5,.99,1.,1.01,1.1,1.5,2.,4.,10.}){
                const double requested=cap*f,next=ambient_footprint::continued(requested,cap);
                if((requested<=cap&&next!=requested)||next<previous||next>=1.25*cap)return 43;
                if(requested>cap&&next<=previous)return 43;
                previous=next;
            }
        }
        for(bool sideways:{false,true}){
            const int normal=sideways?N:M,tangent=sideways?M:N;
            for(int y=0;y<M;++y)for(int x=0;x<N;++x){
                const int v=sideways?x:y,u=sideways?y:x;
                const double depth=(v+.5)/normal;
                const int opponent=int(100.*(2.*depth-1.)+24.*std::sin(6.283185307*(u+.5)/tangent));
                auto* c=&raw[(y*N+x)*4];
                c[0]=128+opponent;c[1]=128;c[2]=128-opponent;c[3]=255;
            }
            gl->glActiveTexture(GL_TEXTURE3);gl->glBindTexture(GL_TEXTURE_2D,tex[1]);
            gl->glTexImage2D(GL_TEXTURE_2D,0,GL_RGBA8,N,M,0,GL_RGBA,GL_UNSIGNED_BYTE,raw.data());
            const auto fit=sideways?QVector4D(.4f,0,.2f,1):QVector4D(0,.4f,1,.2f);
            const int extent=int(.4*(sideways?W:H)),length=sideways?H:W;
            const double shortSide=.2*(sideways?W:H);
            const int near=int(std::ceil(.56*shortSide)),far=extent-8;
            if(near+8>=far||ambient_footprint::reach(far,shortSide)<=ambient_footprint::reach(near,shortSide))return 43;
            // Legacy atlas still has the historical inward drift. The
            // new production compact radial path deliberately integrates
            // the outermost edge rather than consuming interior colors;
            // its changed-path impulse oracle is in compact_effects.cpp.
            for(bool atlas:{true}){
                auto image=draw(false,8,tex[1],QSize(N,M),false,1,0,fit,.8f,atlas);
                if(image.isNull())return 43;
                auto profile=[&](int d,int u){
                    return chroma(sideways?image.pixel(extent-1-d,H-1-u):image.pixel(u,H-1-(extent-1-d)));
                };
                double delta=0.;int count=0;
                for(int u=length/8;u<length*7/8;++u){
                    delta+=profile(far,u)-profile(near,u);
                    ++count;
                }
                delta/=count;
                fprintf(stderr,"ambient broad continuation %c atlas=%d near=%d far=%d mean normalized chroma delta=%.5f\n",sideways?'x':'y',int(atlas),near,far,delta);
                // Average many tangent pixels to eliminate one-code
                // stochastic rounding. The independent linear source
                // gradient increases toward the video interior.
                if(delta<.012)return 43;
            }
        }
        // Local colored patch on neutral surroundings: peak-normalized
        // lateral second moment must increase with outward distance.
        // This distinguishes spherical spreading from simply dimming a ray.
        for(bool sideways:{false,true}){
            for(int y=0;y<M;++y)for(int x=0;x<N;++x){
                int u=sideways?y:x,n=sideways?M:N;
                bool patch=std::abs(u-n/2)<3;
                auto* c=&raw[(y*N+x)*4];c[0]=patch?220:128;c[1]=128;c[2]=patch?36:128;c[3]=255;
            }
            gl->glActiveTexture(GL_TEXTURE3);gl->glBindTexture(GL_TEXTURE_2D,tex[1]);
            gl->glTexImage2D(GL_TEXTURE_2D,0,GL_RGBA8,N,M,0,GL_RGBA,GL_UNSIGNED_BYTE,raw.data());
            const auto fit=sideways?QVector4D(.2f,0,.6f,1):QVector4D(0,.2f,1,.6f);
            auto image=draw(false,8,tex[1],QSize(N,M),false,1,0,fit,.8f,true);
            const int extent=int(.2*(sideways?W:H)),length=sideways?H:W;
            auto at=[&](const QImage&im,int d,int u){return sideways?im.pixel(extent-1-d,H-1-u):im.pixel(u,H-1-(extent-1-d));};
            auto width=[&](int d){
                double sum=0,moment=0,peak=0;
                for(int u=length/8;u<length*7/8;++u){
                    auto c=at(image,d,u);
                    double value=std::max(0.,chroma(c));
                    if(value<.02)value=0; // reject adjacent-code noise
                    peak=std::max(peak,value);sum+=value;moment+=value*(u+.5-length/2.)*(u+.5-length/2.);
                }
                return peak>.025&&sum>0?std::sqrt(moment/sum):-1.;
            };
            double near=width(26),far=width(extent-8);
            fprintf(stderr,"ambient localized patch axis=%c near-width=%.3f far-width=%.3f (ambient spread)\n",sideways?'x':'y',near,far);
            if(near<=0||far<near*1.25)return 40;
        }
        // Exercise actual history shader and GL blend, then reset for seek.
        // A moving localized patch leaves exactly the intended temporal
        // mixture; a discontinuous reset removes it rather than leaking.
        QOpenGLFramebufferObjectFormat temporalFmt;temporalFmt.setInternalTextureFormat(GL_RGBA16F);
        QOpenGLFramebufferObject temporal(QSize(N,M),temporalFmt);
        if(!temporal.isValid())return 41;
        auto history=[&](int location,float alpha,bool reset){
            for(int y=0;y<M;++y)for(int x=0;x<N;++x){
                auto* c=&raw[(y*N+x)*4];c[0]=std::abs(x-location)<5?224:64;c[1]=64;c[2]=64;c[3]=255;
            }
            gl->glActiveTexture(GL_TEXTURE0);gl->glBindTexture(GL_TEXTURE_2D,tex[0]);gl->glTexImage2D(GL_TEXTURE_2D,0,GL_RGBA8,N,M,0,GL_RGBA,GL_UNSIGNED_BYTE,raw.data());
            temporal.bind();gl->glViewport(0,0,N,M);gl->glDisable(GL_DITHER);
            if(reset)gl->glDisable(GL_BLEND);else{gl->glEnable(GL_BLEND);gl->glBlendEquation(GL_FUNC_ADD);gl->glBlendFuncSeparate(GL_SRC_ALPHA,GL_ONE_MINUS_SRC_ALPHA,GL_ZERO,GL_ONE);}
            shader.bind();shader.setUniformValue("historyPass",1);shader.setUniformValue("rgbFrame",0);shader.setUniformValue("pixelLayout",0);shader.setUniformValue("prefilterEnabled",0);
            shader.setUniformValue("historyAlpha",alpha);shader.setUniformValue("backdropTexel",QVector2D(1.f/N,1.f/M));shader.setUniformValue("sourceRect",QVector4D(0,0,1,1));shader.setUniformValue("flipVideo",0);
            vao.bind();gl->glDrawArrays(GL_TRIANGLES,0,3);vao.release();shader.release();gl->glDisable(GL_BLEND);
            return temporal.toImage();
        };
        history(N/4,1,true);auto mixImage=history(3*N/4,.25,false);
        auto fresh=history(3*N/4,1,true);
        auto old=qRed(mixImage.pixel(N/4,M/2)),next=qRed(mixImage.pixel(3*N/4,M/2));
        fprintf(stderr,"ambient temporal mix old=%d new=%d seek-reset old=%d new=%d\n",old,next,qRed(fresh.pixel(N/4,M/2)),qRed(fresh.pixel(3*N/4,M/2)));
        if(std::abs(old-184)>2||std::abs(next-104)>2||std::abs(qRed(fresh.pixel(N/4,M/2))-64)>2||std::abs(qRed(fresh.pixel(3*N/4,M/2))-224)>2)return 41;
        gl->glActiveTexture(GL_TEXTURE0);gl->glBindTexture(GL_TEXTURE_2D,tex[0]);const unsigned char restoredMovie[]={204,204,204,255};
        gl->glTexImage2D(GL_TEXTURE_2D,0,GL_RGBA8,1,1,0,GL_RGBA,GL_UNSIGNED_BYTE,restoredMovie);
        gl->glActiveTexture(GL_TEXTURE3);gl->glBindTexture(GL_TEXTURE_2D,tex[1]);
        const unsigned char restored[]={102,102,102,255};
        gl->glTexImage2D(GL_TEXTURE_2D,0,GL_RGBA8,1,1,0,GL_RGBA,GL_UNSIGNED_BYTE,restored);
    }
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
    // The two-stage source-area prefilter must not turn adversarial
    // fine chroma stripes into large colored patches. Include odd source
    // dimensions and singleton axes; compare against independent exact
    // integer area integration before temporal blending or dithering.
    double maxAreaError=0;
    for(auto sourceSize:{QSize(384,216),QSize(383,217),QSize(385,219),QSize(73,1),QSize(1,59),QSize(1,1)}){
      const int sw=sourceSize.width(),sh=sourceSize.height();
      const QSize rawSize(qMax(1,(sw+47)/48),qMax(1,(sh+47)/48)),preSize(rawSize.width()*6,rawSize.height()*6);
      std::vector<uint8_t> pixels(sw*sh*4);
      for(int y=0;y<sh;y++)for(int x=0;x<sw;x++){const int i=4*(y*sw+x),stripe=(x+2*y)%7;
        pixels[i]=stripe<3?255:0;pixels[i+1]=stripe<3?0:255;pixels[i+2]=stripe<3?255:0;pixels[i+3]=255;}
      gl->glActiveTexture(GL_TEXTURE0);gl->glBindTexture(GL_TEXTURE_2D,tex[0]);gl->glTexImage2D(GL_TEXTURE_2D,0,GL_RGBA8,sw,sh,0,GL_RGBA,GL_UNSIGNED_BYTE,pixels.data());
      QOpenGLFramebufferObjectFormat half;half.setInternalTextureFormat(GL_RGBA16F);
      QOpenGLFramebufferObject pre(preSize,half),raw(rawSize,half);if(!pre.isValid()||!raw.isValid())return 21;
      pre.bind();gl->glViewport(0,0,preSize.width(),preSize.height());gl->glDisable(GL_BLEND);
      gl->glActiveTexture(GL_TEXTURE0);gl->glBindTexture(GL_TEXTURE_2D,tex[0]);
      shader.bind();shader.setUniformValue("rgbFrame",0);shader.setUniformValue("flipVideo",0);shader.setUniformValue("pixelLayout",0);shader.setUniformValue("sourceRect",QVector4D(0,0,1,1));shader.setUniformValue("historyPass",3);
      gl->glUniform2i(shader.uniformLocation("framePixels"),sw,sh);gl->glUniform2i(shader.uniformLocation("prefilterPixels"),preSize.width(),preSize.height());
      vao.bind();gl->glDrawArrays(GL_TRIANGLES,0,3);vao.release();shader.release();
      raw.bind();gl->glViewport(0,0,rawSize.width(),rawSize.height());gl->glActiveTexture(GL_TEXTURE3);gl->glBindTexture(GL_TEXTURE_2D,pre.texture());gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MIN_FILTER,GL_LINEAR);gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MAG_FILTER,GL_LINEAR);gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_S,GL_CLAMP_TO_EDGE);gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_T,GL_CLAMP_TO_EDGE);
      shader.bind();shader.setUniformValue("historyPass",1);shader.setUniformValue("prefilterEnabled",1);shader.setUniformValue("backdrop",3);shader.setUniformValue("historyAlpha",1.f);
      gl->glUniform2i(shader.uniformLocation("prefilterPixels"),preSize.width(),preSize.height());
      vao.bind();gl->glDrawArrays(GL_TRIANGLES,0,3);vao.release();shader.release();
      std::vector<float> actual(rawSize.width()*rawSize.height()*4);
      gl->glReadPixels(0,0,rawSize.width(),rawSize.height(),GL_RGBA,GL_FLOAT,actual.data());
      for(int y=0;y<rawSize.height();++y)for(int x=0;x<rawSize.width();++x){
        const int l=x*sw/rawSize.width(),r=(x+1)*sw/rawSize.width(),b=y*sh/rawSize.height(),t=(y+1)*sh/rawSize.height();
        for(int c=0;c<3;++c){double sum=0.;for(int yy=b;yy<t;++yy)for(int xx=l;xx<r;++xx)sum+=pixels[(yy*sw+xx)*4+c]/255.;
          const auto expected=sum/((r-l)*(t-b));const double err=std::abs(actual[(y*rawSize.width()+x)*4+c]-expected);
          if(err>maxAreaError){maxAreaError=err;if(err>.004)fprintf(stderr,"area %dx%d cell %d,%d channel%d expected %.4f actual %.4f\n",sw,sh,x,y,c,expected,actual[(y*rawSize.width()+x)*4+c]);}
        }
      }
    }
    fprintf(stderr,"area prefilter max channel error=%.6f (before presentation)\n",maxAreaError);
    if(maxAreaError>.004)return 22;
    // This opt-in test covers a missing invariant in the prior RGB-only
    // area fixture: a 2x2 luma pair can contain a linear-interpolation
    // knot of a subsampled chroma plane. The normalized P010 and NV12
    // result must match independent per-luma-center bilinear integration.
    if(qEnvironmentVariableIntValue("MYVID_CHROMA_PREFILTER_TEST")==1){
        auto checkGl=[&](const char* stage){
            GLenum error=gl->glGetError();
            if(error!=GL_NO_ERROR)fprintf(stderr,"Chroma fixture GL error 0x%x at %s\n",unsigned(error),stage);
            return error==GL_NO_ERROR;
        };
        if(!checkGl("before fixture"))return 52;
        GLuint planes[3];gl->glGenTextures(3,planes);
        auto setup=[&](int unit){
            gl->glActiveTexture(GL_TEXTURE0+unit);gl->glBindTexture(GL_TEXTURE_2D,planes[unit]);
            gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MIN_FILTER,GL_LINEAR);
            gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MAG_FILTER,GL_LINEAR);
            gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_S,GL_CLAMP_TO_EDGE);
            gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_T,GL_CLAMP_TO_EDGE);
        };
        GLint alignment=4;gl->glGetIntegerv(GL_UNPACK_ALIGNMENT,&alignment);gl->glPixelStorei(GL_UNPACK_ALIGNMENT,1);
        QMatrix3x3 identity;identity.setToIdentity();
        bool norm16=!ctx.isOpenGLES()||ctx.hasExtension(QByteArrayLiteral("GL_EXT_texture_norm16"));
        for(bool ten:{false,true}){
            if(ten&&!norm16){fprintf(stderr,"SKIP P010 chroma fixture on GLES: GL_EXT_texture_norm16 unavailable (not a P010 pass)\n");continue;}
            double maximum=0.;uint64_t compared=0;
            for(bool planar:{false,true})for(bool flip:{false,true})
            for(auto source:{QSize(96,48),QSize(95,47),QSize(97,49),QSize(73,1),QSize(1,59),QSize(1,1)}){
                const int w=source.width(),h=source.height(),cw=(w+1)/2,ch=(h+1)/2;
                const QSize raw(qMax(1,(w+47)/48),qMax(1,(h+47)/48)),pre(raw.width()*6,raw.height()*6);
                const int norm=((w+pre.width()-1)/pre.width())*((h+pre.height()-1)/pre.height());
                const double divisor=ten?65535.:255.;
                auto code=[&](int n){return uint16_t(ten?((n&1023)<<6):(n&255));};
                std::vector<uint16_t> y(w*h),u(cw*ch),v(cw*ch),uv(cw*ch*2);
                for(int j=0;j<h;++j)for(int i=0;i<w;++i)y[j*w+i]=code(ten?(i*31+j*11+64):(i*11+j*3+16));
                for(int j=0;j<ch;++j)for(int i=0;i<cw;++i){
                    // Aperiodic high-contrast chroma, including transitions
                    // across prefilter-cell boundaries.
                    const bool a=(i*7+j*3)%11<3,b=(i*2+j*5)%7<2;
                    int k=j*cw+i;u[k]=code(ten?(a?960:96):(a?240:24));v[k]=code(ten?(b?896:160):(b?224:40));
                    uv[2*k]=u[k];uv[2*k+1]=v[k];
                }
                auto upload=[&](int unit,int pw,int ph,bool paired,const std::vector<uint16_t>& src){
                    setup(unit);
                    if(ten)gl->glTexImage2D(GL_TEXTURE_2D,0,paired?GL_RG16:GL_R16,pw,ph,0,paired?GL_RG:GL_RED,GL_UNSIGNED_SHORT,src.data());
                    else{std::vector<uint8_t> bytes(src.begin(),src.end());gl->glTexImage2D(GL_TEXTURE_2D,0,paired?GL_RG8:GL_R8,pw,ph,0,paired?GL_RG:GL_RED,GL_UNSIGNED_BYTE,bytes.data());}
                };
                upload(0,w,h,false,y);upload(1,cw,ch,!planar,planar?u:uv);if(planar)upload(2,cw,ch,false,v);
                if(!checkGl("plane upload"))return 52;
                QOpenGLFramebufferObjectFormat half;half.setInternalTextureFormat(GL_RGBA16F);
                QOpenGLFramebufferObject target(pre,half);if(!target.isValid()||!target.bind()||!checkGl("target bind"))return 52;
                gl->glViewport(0,0,pre.width(),pre.height());gl->glDisable(GL_BLEND);gl->glDisable(GL_DITHER);
                // FBO construction may have changed the active texture.
                setup(0);setup(1);if(planar)setup(2);
                if(!shader.bind())return 52;shader.setUniformValue("historyPass",3);shader.setUniformValue("pixelLayout",planar?2:1);
                shader.setUniformValue("sourceTenBit",ten?1:0);
                shader.setUniformValue("planeY",0);shader.setUniformValue("planeUV",1);shader.setUniformValue("planeV",2);
                shader.setUniformValue("flipVideo",flip?1:0);shader.setUniformValue("yuvMatrix",identity);
                shader.setUniformValue("yuvOffset",QVector3D(0,0,0));shader.setUniformValue("yuvScale",QVector3D(1,1,1));
                gl->glUniform2i(shader.uniformLocation("framePixels"),w,h);gl->glUniform2i(shader.uniformLocation("prefilterPixels"),pre.width(),pre.height());
                vao.bind();gl->glDrawArrays(GL_TRIANGLES,0,3);vao.release();shader.release();
                if(!checkGl("draw"))return 52;
                std::vector<float> actual(pre.width()*pre.height()*4,std::numeric_limits<float>::quiet_NaN());
                gl->glReadPixels(0,0,pre.width(),pre.height(),GL_RGBA,GL_FLOAT,actual.data());
                if(!checkGl("readback"))return 52;
                // This reference never groups pairs. It reconstructs the
                // exact existing normalized-centered CLAMP_TO_EDGE chroma
                // sampling model at every luma-pixel center, including odd
                // dimensions and the source vertical flip.
                auto bilinear=[&](const std::vector<uint16_t>& data,int lx,int ly){
                    double cx=std::clamp((lx+.5)*cw/w-.5,0.,double(cw-1));
                    double cy=std::clamp((ly+.5)*ch/h-.5,0.,double(ch-1));
                    int x=int(cx),z=int(cy),xx=qMin(x+1,cw-1),zz=qMin(z+1,ch-1);
                    double a=cx-x,b=cy-z;
                    return ((1.-b)*((1.-a)*data[z*cw+x]+a*data[z*cw+xx])+b*((1.-a)*data[zz*cw+x]+a*data[zz*cw+xx]))/divisor;
                };
                for(int j=0;j<pre.height();++j)for(int i=0;i<pre.width();++i){
                    const int l=i*w/pre.width(),r=(i+1)*w/pre.width(),b=j*h/pre.height(),t=(j+1)*h/pre.height();
                    double expected[4]={0,0,0,double((r-l)*(t-b))/norm};
                    for(int yy=b;yy<t;++yy)for(int xx=l;xx<r;++xx){
                        int sy=flip?h-yy-1:yy;
                        expected[0]+=y[sy*w+xx]/divisor/norm;
                        expected[1]+=bilinear(u,xx,sy)/norm;expected[2]+=bilinear(v,xx,sy)/norm;
                    }
                    for(int c=0;c<4;++c){
                        const double value=actual[4*(j*pre.width()+i)+c];
                        const double err=std::abs(expected[c]-value);
                        if(!std::isfinite(value)||!std::isfinite(expected[c])||!std::isfinite(err)){
                            fprintf(stderr,"Nonfinite chroma fixture %dx%d cell %d,%d channel %d\n",w,h,i,j,c);return 53;
                        }
                        maximum=std::max(maximum,err);++compared;
                    }
                }
            }
            fprintf(stderr,"normalized chroma exact area %s max=%.6f components=%llu\n",ten?"P010/16":"NV12/8",maximum,static_cast<unsigned long long>(compared));
            if(!ten)fprintf(stderr,"normalized exact8 old max=0.003888 candidate max=%.6f (same fixture)\n",maximum);
            // 8-bit bilinear hardware interpolation can round subcodes;
            // tolerate a single 8-bit code, never the much larger missing
            // chroma-knot weight. 16-bit packing has tighter tolerance.
            if(!compared||!std::isfinite(maximum)||maximum>(ten?.0015:.004))return 53;
        }
        gl->glDeleteTextures(3,planes);gl->glPixelStorei(GL_UNPACK_ALIGNMENT,alignment);
        if(!shader.bind())return 52;shader.setUniformValue("pixelLayout",0);shader.setUniformValue("sourceTenBit",0);shader.setUniformValue("flipVideo",0);shader.release();
        if(!checkGl("fixture cleanup"))return 52;
    }
    gl->glActiveTexture(GL_TEXTURE0);gl->glBindTexture(GL_TEXTURE_2D,tex[0]);const unsigned char restored[]={204,204,204,255};gl->glTexImage2D(GL_TEXTURE_2D,0,GL_RGBA8,1,1,0,GL_RGBA,GL_UNSIGNED_BYTE,restored);
    shader.bind();shader.setUniformValue("prefilterEnabled",0);shader.release();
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
            // The original phase grid is now an overlay-only optimization;
            // ambient geometry uses the separate atlas mode (tested above).
            auto reference=draw(true,8,tex[1],size,false,gamma,hue,QVector4D(0,0,1,1),0);
            auto candidate=draw(true,8,grid.texture(),size,true,gamma,hue,QVector4D(0,0,1,1),0);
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
    // Legacy overlapping-widget crop compositor intentionally retired;
    // compact_effects.cpp covers the replacement video-only union.
    gl->glDeleteTextures(2,tex);ctx.doneCurrent();
    return 0;
}
