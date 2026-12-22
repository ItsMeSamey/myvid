#include <QtWidgets>
#include <QOpenGLWidget>
#include <atomic>
#include <QOpenGLContext>
#include <QOffscreenSurface>
#include <mutex>

#include <QOpenGLFunctions>
#include <QOpenGLExtraFunctions>
#include <QOpenGLFramebufferObject>
#include <QOpenGLShaderProgram>
#include <QOpenGLVertexArrayObject>

#include <memory>
#include <QtConcurrent>
#include <mpv/client.h>
#include <mpv/render_gl.h>
#include <functional>
#include <clocale>
#include <cmath>
#include "controls.hpp"
#include "theme.hpp"
#include "mpris.hpp"
extern "C" {
void* my_new(); void* my_handle(void*); void my_drop(void*);
int my_cmd(void*,const char*,const char*,const char*);
char* my_prop(void*,const char*); void my_free(char*);
void my_open(void*,const char*,bool); char* my_poll(void*); void my_loaded(void*);
char* my_sub_search(const char*,const char*,const char*,const char*,const char*,bool);
char* my_sub_download(const char*); char* my_sub_configure(const char*,const char*,const char*);
}
static QString take(char* p){QString s=QString::fromUtf8(p);my_free(p);return s;}
static std::unique_ptr<QOpenGLShaderProgram> fusedProgram(QOpenGLContext* ctx){
 auto program=std::make_unique<QOpenGLShaderProgram>();
 auto source=[&](const char* path){QFile f(path);if(!f.open(QIODevice::ReadOnly))return QByteArray();auto code=f.readAll();if(ctx->isOpenGLES())code.replace("#version 330 core","#version 300 es\nprecision highp float;\nprecision highp int;");return code;};
 if(!program->addShaderFromSourceCode(QOpenGLShader::Vertex,source(":/native_video.vert"))||!program->addShaderFromSourceCode(QOpenGLShader::Fragment,source(":/native_video.frag"))||!program->link()){qWarning()<<program->log();return {};}return program;
}
#ifdef MYVID_NATIVE
extern "C" {
struct NativeFrameInfo { unsigned width,height,ten_bit; double pts; void* context; };
void* my_native_open(const char*);
int my_native_next(void*,NativeFrameInfo*);
int my_native_upload(void*,unsigned,unsigned);
void my_native_close(void*);
void my_native_release_textures(void*);
}
class NativePreview final:public QOpenGLWidget {
 QString path;void* decoder=nullptr;GLuint planes[2]{};QSize size;bool ten=false;NativeFrameInfo info{};QTimer timer;QElapsedTimer clock;double origin=0;bool pending=false;int frames=0;
 std::unique_ptr<QOpenGLShaderProgram> shader;QOpenGLVertexArrayObject vao;
public:
 explicit NativePreview(QString p):path(std::move(p)){resize(960,540);connect(&timer,&QTimer::timeout,this,[this]{update();});}
 ~NativePreview(){makeCurrent();my_native_close(decoder);if(planes[0])context()->extraFunctions()->glDeleteTextures(2,planes);shader.reset();vao.destroy();doneCurrent();}
 void initializeGL()override{
  shader=fusedProgram(context());decoder=my_native_open(path.toUtf8().constData());
  if(!shader||!decoder){QCoreApplication::exit(20);return;}vao.create();timer.start(5);
 }
 void paintGL()override{
  if(!decoder||!shader)return;
  auto gl=context()->extraFunctions();
  if(!pending){int r=my_native_next(decoder,&info);if(r<=0){timer.stop();fprintf(stderr,"Native Qt frames=%d\n",frames);QCoreApplication::exit(r==0&&frames>0?0:21);return;}pending=true;if(!clock.isValid()){origin=info.pts;clock.start();}}
  if(info.pts-origin>clock.elapsed()/1000.0)return;
  pending=false;
  if(size!=QSize(info.width,info.height)||ten!=bool(info.ten_bit)){
   my_native_release_textures(decoder);if(planes[0])gl->glDeleteTextures(2,planes);gl->glGenTextures(2,planes);size=QSize(info.width,info.height);ten=info.ten_bit;
   for(int i=0;i<2;i++){gl->glBindTexture(GL_TEXTURE_2D,planes[i]);gl->glTexImage2D(GL_TEXTURE_2D,0,i?(ten?GL_RG16:GL_RG8):(ten?GL_R16:GL_R8),i?(size.width()+1)/2:size.width(),i?(size.height()+1)/2:size.height(),0,i?GL_RG:GL_RED,ten?GL_UNSIGNED_SHORT:GL_UNSIGNED_BYTE,nullptr);gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MIN_FILTER,GL_LINEAR);gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MAG_FILTER,GL_LINEAR);gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_S,GL_CLAMP_TO_EDGE);gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_T,GL_CLAMP_TO_EDGE);}
  }
  if(my_native_upload(decoder,planes[0],planes[1])){QCoreApplication::exit(22);return;}
  gl->glViewport(0,0,width()*devicePixelRatioF(),height()*devicePixelRatioF());gl->glDisable(GL_BLEND);
  for(int i=0;i<2;i++){gl->glActiveTexture(GL_TEXTURE0+i);gl->glBindTexture(GL_TEXTURE_2D,planes[i]);}
  shader->bind();shader->setUniformValue("historyPass",0);shader->setUniformValue("pixelLayout",1);shader->setUniformValue("planeY",0);shader->setUniformValue("planeUV",1);shader->setUniformValue("flipVideo",1);
  float m[]={1,0,1.5748f,1,-0.1873f,-0.4681f,1,1.8556f,0};QMatrix3x3 matrix(m);shader->setUniformValue("yuvMatrix",matrix);
  shader->setUniformValue("yuvOffset",QVector3D(16.f/255,128.f/255,128.f/255));shader->setUniformValue("yuvScale",QVector3D(255.f/219,255.f/224,255.f/224));
  shader->setUniformValue("videoRect",QVector4D(0,0,1,1));shader->setUniformValue("contrast",1.f);shader->setUniformValue("saturation",1.f);shader->setUniformValue("gammaValue",1.f);shader->setUniformValue("ambientStrength",0.f);shader->setUniformValue("overlayStrength",0.f);
  vao.bind();gl->glDrawArrays(GL_TRIANGLES,0,3);vao.release();shader->release();frames++;
  if(frames==1&&qEnvironmentVariableIsSet("MYVID_NATIVE_VERIFY")){
   unsigned char pixels[16*16*4];gl->glReadPixels(width()/2-8,height()/2-8,16,16,GL_RGBA,GL_UNSIGNED_BYTE,pixels);bool colored=false;for(int i=0;i<sizeof(pixels);i+=4)colored|=qAbs(int(pixels[i])-int(pixels[i+1]))>20||qAbs(int(pixels[i+1])-int(pixels[i+2]))>20;
   if(!colored){QCoreApplication::exit(23);return;}fprintf(stderr,"Native Qt pixel verification passed\n");
  }
 }
};
#endif
class RenderWorker:public QObject{
public:
 mpv_handle* h; mpv_render_context* render=nullptr;  std::unique_ptr<QOpenGLFramebufferObject> history; QElapsedTimer ambientClock; bool resetHistory=false; std::unique_ptr<QOpenGLShaderProgram> effect; QOpenGLVertexArrayObject vao; QRect popupRegion; int strip=0; bool ambient=true; bool separateText=false; QSize source; double aspect=0;

 QOpenGLContext* ctx=nullptr;QOffscreenSurface* surface=nullptr;std::unique_ptr<QOpenGLFramebufferObject> frame;
 std::atomic_bool pending{false};std::atomic_bool stopped{false};std::mutex mutex;GLsync fence=nullptr,consumerFence=nullptr;double dpr=1;QSize target;std::function<void()> ready;
 QOpenGLContext* context(){return ctx;}
 static void* proc(void*,const char* n){return reinterpret_cast<void*>(QOpenGLContext::currentContext()->getProcAddress(n));}
 static void updated(void* p){static_cast<RenderWorker*>(p)->request();}
 explicit RenderWorker(mpv_handle* handle):h(handle){}
 void request(){if(stopped||pending.exchange(true))return;QMetaObject::invokeMethod(this,[this]{pending=false;renderNext();},Qt::QueuedConnection);}
 void renderNext(){
  if(stopped||!ctx||!surface||target.isEmpty())return;
  std::unique_lock<std::mutex> lock(mutex,std::try_to_lock);if(!lock.owns_lock()){QTimer::singleShot(2,this,[this]{request();});return;}
  if(!ctx->makeCurrent(surface))return;
  auto gl=ctx->extraFunctions();
  if(consumerFence){auto state=gl->glClientWaitSync(consumerFence,0,0);if(state==GL_TIMEOUT_EXPIRED){ctx->doneCurrent();QTimer::singleShot(2,this,[this]{request();});return;}gl->glDeleteSync(consumerFence);consumerFence=nullptr;}
  if(fence){auto state=gl->glClientWaitSync(fence,0,0);if(state==GL_TIMEOUT_EXPIRED){ctx->doneCurrent();QTimer::singleShot(2,this,[this]{request();});return;}gl->glDeleteSync(fence);fence=nullptr;}
  if(!render)initializeRenderer();
  // Subtitles are composited by the renderer: keep the target at physical display resolution.
  QSize renderSize=target;
  if(separateText&&source.isValid()&&aspect>0){double fittedW=qMin(double(target.width()),target.height()*aspect),fittedH=qMin(double(target.height()),target.width()/aspect);double scale=qMin(1.0,qMin(source.width()/fittedW,source.height()/fittedH));renderSize=QSize(qMax(1,qRound(fittedW*scale)),qMax(1,qRound(fittedH*scale)));}
  if(!frame||frame->size()!=renderSize)frame=std::make_unique<QOpenGLFramebufferObject>(renderSize);
  if(frame->isValid()){frame->bind();drawFrame();fence=gl->glFenceSync(GL_SYNC_GPU_COMMANDS_COMPLETE,0);gl->glFlush();}
  ctx->doneCurrent();lock.unlock();if(ready)ready();
 }
 void cleanup(){stopped=true;if(ctx&&ctx->makeCurrent(surface)){auto gl=ctx->extraFunctions();if(fence)gl->glDeleteSync(fence);if(consumerFence)gl->glDeleteSync(consumerFence);frame.reset();history.reset();effect.reset();vao.destroy();if(render){mpv_render_context_set_update_callback(render,nullptr,nullptr);mpv_render_context_free(render);render=nullptr;}ctx->doneCurrent();}delete ctx;ctx=nullptr;}
 void initializeRenderer(){
  mpv_opengl_init_params gl{proc,nullptr};
  mpv_render_param params[]={{MPV_RENDER_PARAM_API_TYPE,(void*)MPV_RENDER_API_TYPE_OPENGL},{MPV_RENDER_PARAM_OPENGL_INIT_PARAMS,&gl},{MPV_RENDER_PARAM_INVALID,nullptr}};
  if(mpv_render_context_create(&render,h,params)<0){qWarning("Cannot initialize mpv OpenGL renderer");return;}
  mpv_render_context_set_update_callback(render,updated,this);
  effect=fusedProgram(ctx);if(effect)vao.create();
 }
 void drawFrame(){
  if(!render){auto f=context()->functions();f->glClearColor(0,0,0,1);f->glClear(GL_COLOR_BUFFER_BIT);return;}
  mpv_opengl_fbo fbo{int(frame->handle()),frame->width(),frame->height(),0};int flip=1,block=0;
  mpv_render_param params[]={{MPV_RENDER_PARAM_OPENGL_FBO,&fbo},{MPV_RENDER_PARAM_FLIP_Y,&flip},{MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME,&block},{MPV_RENDER_PARAM_INVALID,nullptr}};
  mpv_render_context_render(render,params);
  if(resetHistory){history.reset();ambientClock.invalidate();resetHistory=false;}
  int w=fbo.w,h=fbo.h,vw=w,vh=h;
  if(aspect>0&&source.isValid()){if(double(w)/h>aspect)vw=qBound(1,qRound(h*aspect),w);else vh=qBound(1,qRound(w/aspect),h);}
  int x=(w-vw)/2,y=(h-vh)/2;
  if(!effect||(!ambient&&!strip&&popupRegion.isEmpty())){history.reset();ambientClock.invalidate();return;}
  // Sample the video directly into one tiny temporal history; no scratch copy.
  QSize tiny(qBound(1,(vw+47)/48,80),qBound(1,(vh+47)/48,45));
  bool fresh=!history||history->size()!=tiny;
  if(fresh){QOpenGLFramebufferObjectFormat fmt;fmt.setInternalTextureFormat(GL_RGBA16F);history=std::make_unique<QOpenGLFramebufferObject>(tiny,fmt);if(!history->isValid())history=std::make_unique<QOpenGLFramebufferObject>(tiny);}
  if(!history->isValid())return;
  if(fresh&&qEnvironmentVariableIsSet("MYVID_EFFECT_PROFILE"))fprintf(stderr,"Fused history %dx%d, <= %d bytes; video %dx%d\n",tiny.width(),tiny.height(),tiny.width()*tiny.height()*8,w,h);
  auto gl=ctx->extraFunctions();
  gl->glBindFramebuffer(GL_FRAMEBUFFER,history->handle());gl->glViewport(0,0,tiny.width(),tiny.height());
  gl->glDisable(GL_SCISSOR_TEST);gl->glDisable(GL_DEPTH_TEST);gl->glDisable(GL_STENCIL_TEST);gl->glDisable(GL_CULL_FACE);gl->glColorMask(GL_TRUE,GL_TRUE,GL_TRUE,GL_TRUE);
  float alpha=ambientClock.isValid()?float(1-std::exp(-qBound(0.001,ambientClock.restart()/1000.0,1.0)/0.35)):1.f;if(!ambientClock.isValid())ambientClock.start();
  gl->glActiveTexture(GL_TEXTURE0);gl->glBindSampler(0,0);gl->glBindTexture(GL_TEXTURE_2D,frame->texture());gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MIN_FILTER,GL_LINEAR);gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MAG_FILTER,GL_LINEAR);
  if(fresh)gl->glDisable(GL_BLEND);else{gl->glEnable(GL_BLEND);gl->glBlendEquation(GL_FUNC_ADD);gl->glBlendFunc(GL_SRC_ALPHA,GL_ONE_MINUS_SRC_ALPHA);}
  effect->bind();effect->setUniformValue("historyPass",1);effect->setUniformValue("historyAlpha",fresh?1.f:alpha);effect->setUniformValue("rgbFrame",0);effect->setUniformValue("sourceRect",QVector4D(float(x)/w,float(y)/h,float(vw)/w,float(vh)/h));effect->setUniformValue("backdropTexel",QVector2D(1.f/tiny.width(),1.f/tiny.height()));vao.bind();gl->glDrawArrays(GL_TRIANGLES,0,3);vao.release();effect->release();gl->glDisable(GL_BLEND);
  gl->glBindFramebuffer(GL_FRAMEBUFFER,fbo.fbo);
 }

};
class Video:public QOpenGLWidget{
 mpv_handle* h;QThread thread;RenderWorker* worker=nullptr;QOffscreenSurface* surface=nullptr;bool ambient=true;bool separateText=false;QSize source;double aspect=0;int strip=0;QRect popup;std::atomic_bool presentationQueued{false};bool retry=false,initialized=false;std::function<void()> onReady;GLuint readFbo=0;std::unique_ptr<QOpenGLShaderProgram> presentation;QOpenGLVertexArrayObject presentationVao;QHash<QByteArray,int> adjustments;
 void syncState(){if(!worker)return;auto w=worker;auto size=QSize(qRound(width()*devicePixelRatioF()),qRound(height()*devicePixelRatioF()));auto d=devicePixelRatioF();auto a=ambient;auto separate=separateText;auto s=source;auto ar=aspect;auto st=strip;auto p=popup;QMetaObject::invokeMethod(w,[=]{w->target=size;w->dpr=d;w->ambient=a;w->separateText=separate;w->source=s;w->aspect=ar;w->strip=st;w->popupRegion=p;w->request();},Qt::QueuedConnection);}
public:
 Video(mpv_handle* handle,QWidget* parent):QOpenGLWidget(parent),h(handle){QSurfaceFormat f;f.setDepthBufferSize(0);f.setStencilBufferSize(0);f.setSamples(0);setFormat(f);setMinimumSize(320,180);setFocusPolicy(Qt::StrongFocus);setUpdateBehavior(QOpenGLWidget::PartialUpdate);}
 void resetAmbient(){if(worker)QMetaObject::invokeMethod(worker,[w=worker]{w->resetHistory=true;w->request();},Qt::QueuedConnection);}
 void setAdjustment(const QByteArray& key,int value){adjustments[key]=value;update();}
 void setSeparateText(bool on){if(separateText!=on){separateText=on;syncState();}}
 void setAmbient(bool on){if(ambient!=on){ambient=on;syncState();}}
 void videoSize(QSize s,double a){if(source!=s||aspect!=a){source=s;aspect=a;syncState();}}
 void blurPopup(QRect r){if(popup!=r){popup=r;syncState();update();}}
 void blurStrip(int h){if(strip!=h){strip=h;syncState();update();}}
 ~Video(){if(worker){QMetaObject::invokeMethod(worker,[w=worker]{w->cleanup();},Qt::BlockingQueuedConnection);thread.quit();thread.wait();if(readFbo){makeCurrent();context()->extraFunctions()->glDeleteFramebuffers(1,&readFbo);doneCurrent();}delete surface;}makeCurrent();presentation.reset();presentationVao.destroy();doneCurrent();}
 void initializeGL()override{presentation=fusedProgram(context());if(presentation)presentationVao.create();}
 void prepare(std::function<void()> callback){
  if(initialized){callback();return;}onReady=std::move(callback);
  if(worker)return;
  makeCurrent();auto ctx=new QOpenGLContext;ctx->setFormat(context()->format());ctx->setShareContext(context());if(!ctx->create()){delete ctx;doneCurrent();qWarning("Cannot create shared rendering context");return;}
  surface=new QOffscreenSurface;surface->setFormat(ctx->format());surface->create();doneCurrent();
  worker=new RenderWorker(h);worker->ctx=ctx;worker->surface=surface;worker->ready=[this]{if(!presentationQueued.exchange(true))QMetaObject::invokeMethod(this,[this]{update();},Qt::QueuedConnection);};
  ctx->moveToThread(&thread);worker->moveToThread(&thread);connect(&thread,&QThread::finished,worker,&QObject::deleteLater);thread.start();QMetaObject::invokeMethod(worker,[this,w=worker]{if(w->ctx->makeCurrent(w->surface)){w->initializeRenderer();w->ctx->doneCurrent();}bool ok=w->render!=nullptr;QMetaObject::invokeMethod(this,[this,ok]{if(!ok){qWarning("Cannot initialize renderer");return;}initialized=true;syncState();if(onReady){auto cb=std::move(onReady);cb();}},Qt::QueuedConnection);},Qt::QueuedConnection);
 }
 void resizeGL(int,int)override{syncState();}
 void paintGL()override{
  presentationQueued.store(false);
  if(!worker||!initialized){auto gl=context()->functions();gl->glClearColor(0,0,0,1);gl->glClear(GL_COLOR_BUFFER_BIT);return;}
  std::unique_lock<std::mutex> lock(worker->mutex,std::try_to_lock);if(!lock.owns_lock()){scheduleRetry();return;}
  auto gl=context()->extraFunctions();if(!worker->frame||!worker->fence){scheduleRetry();return;}
  auto state=gl->glClientWaitSync(worker->fence,0,0);if(state==GL_TIMEOUT_EXPIRED){scheduleRetry();return;}
  if(presentation){
   int w=worker->frame->width(),h=worker->frame->height(),vw=w,vh=h;
   if(worker->aspect>0&&worker->source.isValid()){if(double(w)/h>worker->aspect)vw=qBound(1,qRound(h*worker->aspect),w);else vh=qBound(1,qRound(w/worker->aspect),h);}
   QVector4D srcRect(float((w-vw)/2)/w,float((h-vh)/2)/h,float(vw)/w,float(vh)/h);
   double ar=worker->aspect>0?worker->aspect:double(w)/h;
   double fittedW=qMin(double(width()),height()*ar),fittedH=qMin(double(height()),width()/ar);
   QVector4D rect(float((width()-fittedW)/2/width()),float((height()-fittedH)/2/height()),float(fittedW/width()),float(fittedH/height()));
   auto region=[&](QRect r){return QVector4D(float(r.x())/width(),float(height()-r.y()-r.height())/height(),float(r.width())/width(),float(r.height())/height());};
   gl->glBindFramebuffer(GL_FRAMEBUFFER,defaultFramebufferObject());gl->glViewport(0,0,qRound(width()*devicePixelRatioF()),qRound(height()*devicePixelRatioF()));
   gl->glDisable(GL_BLEND);gl->glDisable(GL_SCISSOR_TEST);gl->glDisable(GL_DEPTH_TEST);gl->glDisable(GL_STENCIL_TEST);gl->glDisable(GL_CULL_FACE);
   auto bind=[&](int unit,GLuint tex){gl->glActiveTexture(GL_TEXTURE0+unit);gl->glBindSampler(unit,0);gl->glBindTexture(GL_TEXTURE_2D,tex);gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MIN_FILTER,GL_LINEAR);gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_MAG_FILTER,GL_LINEAR);gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_S,GL_CLAMP_TO_EDGE);gl->glTexParameteri(GL_TEXTURE_2D,GL_TEXTURE_WRAP_T,GL_CLAMP_TO_EDGE);};
   bind(0,worker->frame->texture());auto history=worker->history.get();bind(1,history?history->texture():worker->frame->texture());
   presentation->bind();presentation->setUniformValue("historyPass",0);presentation->setUniformValue("preserveMargins",worker->separateText?0:1);presentation->setUniformValue("pixelLayout",0);presentation->setUniformValue("rgbFrame",0);presentation->setUniformValue("backdrop",1);presentation->setUniformValue("videoRect",rect);presentation->setUniformValue("sourceRect",srcRect);
   presentation->setUniformValue("overlayRect",region(popup));presentation->setUniformValue("stripRect",region(QRect(0,height()-strip,width(),strip)));
   presentation->setUniformValue("backdropTexel",QVector2D(history?1.f/history->width():1.f/w,history?1.f/history->height():1.f/h));
   presentation->setUniformValue("brightness",adjustments.value("brightness")/100.f);presentation->setUniformValue("contrast",1.f+adjustments.value("contrast")/100.f);presentation->setUniformValue("saturation",1.f+adjustments.value("saturation")/100.f);presentation->setUniformValue("gammaValue",float(std::pow(2.0,adjustments.value("gamma")/100.0)));presentation->setUniformValue("hue",float(adjustments.value("hue")*3.141592653589793/100.0));presentation->setUniformValue("ambientStrength",ambient&&history?0.8f:0.f);presentation->setUniformValue("overlayStrength",history?1.f:0.f);
   presentationVao.bind();gl->glDrawArrays(GL_TRIANGLES,0,3);presentationVao.release();presentation->release();gl->glActiveTexture(GL_TEXTURE0);
  }else{
   if(!readFbo)gl->glGenFramebuffers(1,&readFbo);
   gl->glBindFramebuffer(GL_READ_FRAMEBUFFER,readFbo);gl->glFramebufferTexture2D(GL_READ_FRAMEBUFFER,GL_COLOR_ATTACHMENT0,GL_TEXTURE_2D,worker->frame->texture(),0);gl->glBindFramebuffer(GL_DRAW_FRAMEBUFFER,defaultFramebufferObject());gl->glBlitFramebuffer(0,0,worker->frame->width(),worker->frame->height(),0,0,qRound(width()*devicePixelRatioF()),qRound(height()*devicePixelRatioF()),GL_COLOR_BUFFER_BIT,GL_LINEAR);gl->glBindFramebuffer(GL_FRAMEBUFFER,defaultFramebufferObject());
  }
  if(worker->consumerFence)gl->glDeleteSync(worker->consumerFence);
  worker->consumerFence=gl->glFenceSync(GL_SYNC_GPU_COMMANDS_COMPLETE,0);gl->glFlush();
 }
 bool testPresentation(){
  if(!presentation||!worker)return false;
  auto img=grabFramebuffer();if(img.isNull())return false;
  int colored=0;for(int y=img.height()/4;y<img.height()*3/4;y+=8)for(int x=img.width()/4;x<img.width()*3/4;x+=8){auto c=img.pixelColor(x,y);if(qMax(c.red(),qMax(c.green(),c.blue()))-qMin(c.red(),qMin(c.green(),c.blue()))>20)colored++;}
  std::lock_guard<std::mutex> lock(worker->mutex);
  bool bounded=worker->history&&worker->history->width()<=80&&worker->history->height()<=45;
  fprintf(stderr,"Fused presentation: colored samples=%d, history bounded=%d\n",colored,bounded);
  if(qEnvironmentVariableIsSet("MYVID_TEST_FRAME"))img.save(qEnvironmentVariable("MYVID_TEST_FRAME"));
  return colored>10&&bounded;
 }
 void scheduleRetry(){if(!retry){retry=true;QTimer::singleShot(5,this,[this]{retry=false;update();});}}
};
class FrostBar:public QWidget{public:using QWidget::QWidget;protected:void paintEvent(QPaintEvent*)override{QPainter p(this);auto c=palette().color(QPalette::Window);c.setAlpha(205);p.fillRect(rect(),c);}};
class Window:public QMainWindow{
 DesktopTheme& theme;bool ambient=true;bool altTap=false;QMenuBar* detailed=nullptr;
 void* p;Video* video=nullptr;QWidget* videoHost;Timeline *seek;QSlider *volume;QLabel *time,*status,*titleLabel;IconButton *play,*mute,*fullButton=nullptr,*tuneButton=nullptr; QPointer<QWidget> effectPopup,inlinePopup; QLabel* sampleSubtitle=nullptr; QLabel* liveSubtitle=nullptr; bool previewActive=false,backendSubtitleHidden=false; IconButton* queueButton=nullptr; QHash<QByteArray,int> pendingEffects; QTimer effectTimer; int audioDelayMs=0;QWidget* bar=nullptr;QTimer timer,speedTimer,hideTimer; QElapsedTimer volumeIntent,seekIntent,pauseIntent,muteIntent; bool seeking=false;double wheelRemainder=0; int speedTenths=10,speedRetries=0,lastSubPos=-1; int subtitlePosition=100,subtitleDelayMs=0; double subtitleScale=0.85;
 MediaBus* mediaBus=nullptr;
 int audioSpeed=10,videoSpeed=10; bool audioOnly=false; QString speedPath,artPath,artSource,pendingArt; QTemporaryDir artworkDir; QProcess* artworkProcess=nullptr;
 void refreshMedia(){
  auto path=get("path");if(path.isEmpty()||tracksSnapshot.isEmpty())return;
  bool moving=false;for(auto v:tracksSnapshot){auto o=v.toObject();if(o.value("type")=="video"&&!o.value("albumart").toBool()&&!o.value("image").toBool())moving=true;}
  if(speedPath!=path||audioOnly==moving){speedPath=path;audioOnly=!moving;speedTenths=audioOnly?audioSpeed:videoSpeed;cmd("set","speed",QString::number(speedTenths/10.0));}
  if(artSource==path){
   if(!pendingArt.isEmpty()&&QFileInfo(pendingArt).size()>0){artPath=QUrl::fromLocalFile(pendingArt).toString();pendingArt.clear();}
   return;
  }
  artSource=path;artPath.clear();pendingArt.clear();
  if(artworkProcess){artworkProcess->kill();artworkProcess->deleteLater();artworkProcess=nullptr;}
  if(qEnvironmentVariableIsSet("MYVID_HEADLESS_TEST"))return;
  auto fallback=artworkDir.filePath("fallback.png");if(!QFile::exists(fallback))QIcon(":/myvid.svg").pixmap(128,128).save(fallback);artPath=QUrl::fromLocalFile(fallback).toString();
  // Never open a second connection to a forward-only or archive stream.
  if(!QFileInfo(path).isFile()){
   if(moving||get("vid")!="no"){auto target=artworkDir.filePath(QString::number(qHash(path))+".jpg");QTimer::singleShot(1200,this,[this,path,target]{if(artSource==path){pendingArt=target;cmd("screenshot-to-file",target,"video");}});}
   return;
  }
  auto output=artworkDir.filePath(QString::number(qHash(path))+".jpg");
  auto proc=new QProcess(this);artworkProcess=proc;
  connect(proc,qOverload<int,QProcess::ExitStatus>(&QProcess::finished),this,[this,proc,path,output](int code,QProcess::ExitStatus){if(artworkProcess==proc){artworkProcess=nullptr;if(code==0&&artSource==path&&QFileInfo(output).size()>0)artPath=QUrl::fromLocalFile(output).toString();}proc->deleteLater();});
  QStringList args{"-nostdin","-loglevel","error","-y","-threads","1"};
  if(moving)args<<"-ss"<<QString::number(qMin(5.0,get("duration").toDouble()*0.1));
  args<<"-i"<<path<<"-map"<<"0:v:0"<<"-frames:v"<<"1"<<"-vf"<<"scale=320:320:force_original_aspect_ratio=decrease"<<"-threads"<<"1"<<output;
  proc->start("ffmpeg",args);QTimer::singleShot(8000,proc,[proc]{if(proc->state()!=QProcess::NotRunning)proc->kill();});
 }

 QHash<QByteArray,QString> properties;
 QJsonArray tracksSnapshot,playlistSnapshot;
 static QJsonValue nodeJson(const mpv_node& n){
  switch(n.format){
   case MPV_FORMAT_STRING:return QString::fromUtf8(n.u.string);
   case MPV_FORMAT_FLAG:return bool(n.u.flag);
   case MPV_FORMAT_INT64:return double(n.u.int64);
   case MPV_FORMAT_DOUBLE:return n.u.double_;
   case MPV_FORMAT_NODE_ARRAY:{QJsonArray a;for(int i=0;i<n.u.list->num;i++)a.append(nodeJson(n.u.list->values[i]));return a;}
   case MPV_FORMAT_NODE_MAP:{QJsonObject o;for(int i=0;i<n.u.list->num;i++)o.insert(QString::fromUtf8(n.u.list->keys[i]),nodeJson(n.u.list->values[i]));return o;}
   default:return {};
  }
 }
 QString get(const char* k){if(QByteArray(k)=="art-url")return artPath;
  QByteArray key(k);
  if(key=="subtitle-source")return take(my_prop(p,k));
  if(!properties.contains(key))return {};
  return properties.value(key);
 }
 void speedSettings(){
  auto pop=new QWidget(videoHost,Qt::Widget);pop->setAttribute(Qt::WA_DeleteOnClose);auto form=new QFormLayout(pop);
  for(bool isAudio:{true,false}){auto box=new QDoubleSpinBox;box->setRange(0.1,10);box->setDecimals(1);box->setSingleStep(0.1);box->setSuffix("x");box->setValue((isAudio?audioSpeed:videoSpeed)/10.0);auto hint=new QLabel;auto explain=[=]{hint->setText(QString("1 minute plays in %1 seconds").arg(60/box->value(),0,'f',1));};explain();form->addRow(isAudio?"Audio":"Video",box);form->addRow("",hint);connect(box,&QDoubleSpinBox::valueChanged,pop,[=,this](double n){int rate=qRound(n*10);(isAudio?audioSpeed:videoSpeed)=rate;QSettings("myvid","myvid").setValue(isAudio?"audioSpeed":"videoSpeed",rate);if(audioOnly==isAudio)setSpeed(rate);explain();});}
  placePopup(pop,QCursor::pos());
 }
 void setSpeed(int n){speedTenths=qBound(1,n,100);(audioOnly?audioSpeed:videoSpeed)=speedTenths;if(!qEnvironmentVariableIsSet("MYVID_HEADLESS_TEST")&&!qEnvironmentVariableIsSet("MYVID_TEST_NO_PREFS"))QSettings("myvid","myvid").setValue(audioOnly?"audioSpeed":"videoSpeed",speedTenths);status->setText(get("hwdec-current")+"  "+QString::number(speedTenths/10.0,'f',1)+"x");cmd("set","speed",QString::number(speedTenths/10.0,'f',1));}
 void togglePause(){reveal();pauseIntent.start();bool paused=get("pause")=="yes";properties["pause"]=paused?"no":"yes";play->icon(paused?"pause":"play");cmd("set","pause",paused?"no":"yes");}
 void changeVolume(int n){volumeIntent.start();n=qBound(0,n,200);{QSignalBlocker b(volume);volume->setValue(n);}volume->setToolTip(QString("Volume: %1%").arg(n));cmd("set","volume",QString::number(qEnvironmentVariableIsSet("MYVID_QUIET_TEST")?qMin(n,5):n));}
 void seekBy(int seconds){seekIntent.start();double dur=get("duration").toDouble();if(dur>0){seek->setValue(qBound(0,seek->value()+qRound(seconds/dur*10000),10000));time->setText(stamp(seek->value()*dur/10000)+" / "+stamp(dur));}cmd("seek",QString::number(seconds),"relative");}
 void toggleMute(){muteIntent.start();bool muted=get("mute")=="yes";properties["mute"]=muted?"no":"yes";mute->icon(muted?"volume":"mute");cmd("set","mute",muted?"no":"yes");}

 void cmd(const char* a,const QString& b={},const QString& c={}){
  if(video&&QByteArray(a)=="set"&&(b=="brightness"||b=="contrast"||b=="saturation"||b=="gamma"||b=="hue")){properties[b.toUtf8()]=c;video->setAdjustment(b.toUtf8(),c.toInt());return;}
  my_cmd(p,a,b.toUtf8().constData(),c.toUtf8().constData());
 }
 bool handleKey(QKeyEvent* e){
  auto focus=QApplication::focusWidget();
  if(inlinePopup&&focus&&inlinePopup->isAncestorOf(focus)){
   if(e->key()==Qt::Key_Escape){closeInline();return true;}
   return false;
  }
  if(e->matches(QKeySequence::Paste)){paste();return true;}
  if(e->matches(QKeySequence::Open)){files();return true;}
  if(e->matches(QKeySequence::Quit)){close();return true;}
  if(e->modifiers()==Qt::ControlModifier&&e->key()==Qt::Key_L){paste();return true;}
  if(e->modifiers()==Qt::ControlModifier&&e->key()==Qt::Key_P){queue();return true;}
  if(e->modifiers()&(Qt::ControlModifier|Qt::AltModifier|Qt::MetaModifier))return false;
  switch(e->key()){
   case Qt::Key_Right:seekBy(e->modifiers()&Qt::ShiftModifier?30:5);break;
   case Qt::Key_Left:seekBy(e->modifiers()&Qt::ShiftModifier?-30:-5);break;
   case Qt::Key_Up:changeVolume(volume->value()+5);break;
   case Qt::Key_Down:changeVolume(volume->value()-5);break;
   case Qt::Key_BracketLeft:setSubtitleDelay(subtitleDelayMs-100,true);break;
   case Qt::Key_BracketRight:setSubtitleDelay(subtitleDelayMs+100,true);break;
   case Qt::Key_S:setSpeed(speedTenths-1);break;
   case Qt::Key_D:setSpeed(speedTenths+1);break;
   case Qt::Key_J:cmd("cycle","sid");cmd("show-text","Subtitle: "+get("sid"));break;
   case Qt::Key_K:cmd("cycle","aid");cmd("show-text","Audio: "+get("aid"));break;
   case Qt::Key_L:cmd("cycle","vid");cmd("show-text","Video: "+get("vid"));break;
   case Qt::Key_M:case Qt::Key_VolumeMute:if(!e->isAutoRepeat())toggleMute();break;
   case Qt::Key_VolumeUp:changeVolume(volume->value()+5);break;
   case Qt::Key_VolumeDown:changeVolume(volume->value()-5);break;
   case Qt::Key_Space:case Qt::Key_P:case Qt::Key_MediaTogglePlayPause:if(!e->isAutoRepeat())togglePause();break;
   case Qt::Key_MediaPlay:cmd("set","pause","no");break;
   case Qt::Key_MediaPause:cmd("set","pause","yes");break;
   case Qt::Key_MediaStop:cmd("stop");break;
   case Qt::Key_MediaNext:case Qt::Key_Greater:cmd("playlist-next","force");break;
   case Qt::Key_MediaPrevious:case Qt::Key_Less:cmd("playlist-prev","force");break;
   case Qt::Key_Home:cmd("seek","0","absolute");break;
   case Qt::Key_End:cmd("seek","100","absolute-percent");break;
   case Qt::Key_Backspace:setSpeed(10);break;
   case Qt::Key_Plus:case Qt::Key_Equal:setSpeed(speedTenths+1);break;
   case Qt::Key_Minus:setSpeed(speedTenths-1);break;
   case Qt::Key_0:changeVolume(volume->value()+5);break;
   case Qt::Key_9:changeVolume(volume->value()-5);break;
   case Qt::Key_Q:close();break;
   case Qt::Key_F:case Qt::Key_F11:if(!e->isAutoRepeat())fullscreen();break;
   case Qt::Key_Escape:if(inlinePopup){closeInline();break;}if(isFullScreen())fullscreen();break;
   default:return false;
  }
  return true;
 }
 void ambientAction(QMenu* menu){
  auto a=menu->addAction("Ambient mode");a->setCheckable(true);a->setChecked(ambient);
  connect(a,&QAction::toggled,this,[this](bool on){ambient=on;if(video)video->setAmbient(on);cmd("set","sub-use-margins",on?"no":"yes");if(!qEnvironmentVariableIsSet("MYVID_HEADLESS_TEST"))QSettings("myvid","myvid").setValue("ambient",on);});
 }
 void themeMenu(QMenu* menu){
  auto group=new QActionGroup(menu);group->setExclusive(true);
  for(auto mode:{"system","dark","light"}){auto a=menu->addAction(QString(mode)=="system"?"System theme":QString(mode)=="dark"?"Dark":"Light");a->setCheckable(true);a->setChecked(theme.mode()==mode);group->addAction(a);connect(a,&QAction::triggered,this,[this,mode]{theme.setMode(mode);});}
 }
 void toggleMenus(){if(inlinePopup){closeInline();return;}contextMenu(videoHost->mapToGlobal(QPoint(videoHost->width()/2,videoHost->height()-bar->height())));}
 void setupMenus(){}
 void setSubtitleDelay(int ms,bool osd=false){subtitleDelayMs=qBound(-3600000,ms,3600000);cmd("set","sub-delay",QString::number(subtitleDelayMs/1000.0,'f',3));if(osd)cmd("show-text",QString("Subtitle delay: %1 ms").arg(subtitleDelayMs));}
 void setSubtitleScale(double n){subtitleScale=qBound(0.25,n,4.0);updateSample();cmd("set","sub-scale",QString::number(subtitleScale,'f',2));if(!qEnvironmentVariableIsSet("MYVID_HEADLESS_TEST")&&!qEnvironmentVariableIsSet("MYVID_TEST_SUB_DIALOG"))QSettings("myvid","myvid").setValue("subtitleScale",subtitleScale);}
 void setSubtitlePosition(int n){subtitlePosition=qBound(0,n,100);positionBar();if(!qEnvironmentVariableIsSet("MYVID_HEADLESS_TEST")&&!qEnvironmentVariableIsSet("MYVID_TEST_SUB_DIALOG"))QSettings("myvid","myvid").setValue("subtitlePosition",subtitlePosition);}
 void subtitleSettings(){
  auto pop=new QWidget(videoHost,Qt::Widget);pop->setAttribute(Qt::WA_DeleteOnClose);pop->setProperty("subtitleSettings",true);auto form=new QFormLayout(pop);
  auto size=new QSpinBox;size->setRange(25,400);size->setSuffix("%");size->setSingleStep(10);size->setValue(qRound(subtitleScale*100));
  auto pos=new QSlider(Qt::Vertical);pos->setRange(0,100);pos->setInvertedAppearance(true);pos->setValue(subtitlePosition);pos->setMinimumHeight(130);
  auto preview=new QLabel;preview->setMinimumSize(230,140);preview->setAlignment(Qt::AlignCenter);
  auto draw=[=]{QPixmap pix(230,140);pix.fill(Qt::transparent);QPainter p(&pix);p.setRenderHint(QPainter::Antialiasing);QFont f=p.font();f.setPixelSize(qBound(8,qRound(14*size->value()/100.0),45));f.setBold(true);p.setFont(f);int h=p.fontMetrics().height();int y=8+qRound((124-h)*pos->value()/100.0);QRect r(6,y,218,h);p.setPen(Qt::black);p.drawText(r.translated(1,1),Qt::AlignCenter,"Sample subtitle");p.setPen(Qt::white);p.drawText(r,Qt::AlignCenter,"Sample subtitle");preview->setPixmap(pix);};
  auto visual=new QWidget;auto row=new QHBoxLayout(visual);row->setContentsMargins(0,0,0,0);row->addWidget(preview);auto rail=new QVBoxLayout;rail->addWidget(new QLabel("Top"));rail->addWidget(pos,1,Qt::AlignHCenter);rail->addWidget(new QLabel("Bottom"));row->addLayout(rail);
  auto delay=new QDoubleSpinBox;delay->setRange(-3600,3600);delay->setDecimals(3);delay->setSingleStep(0.1);delay->setSuffix(" s");delay->setValue(subtitleDelayMs/1000.0);
  auto timing=new QLabel;auto timingText=[=]{timing->setText(delay->value()==0?"In sync":QString("%1 ms %2").arg(qAbs(qRound(delay->value()*1000))).arg(delay->value()<0?"earlier":"later"));};timingText();
  form->addRow("Position",visual);form->addRow("Text size",size);form->addRow("Timing",delay);form->addRow("",timing);
  auto style=new QCheckBox("Override embedded ASS styling");style->setChecked(get("sub-ass-override")=="force");form->addRow(style);
  auto reset=new QPushButton("Reset to bottom / default");form->addRow(reset);
  connect(size,&QSpinBox::valueChanged,pop,[=,this](int n){setSubtitleScale(n/100.0);draw();});
  connect(pos,&QSlider::valueChanged,pop,[=,this](int n){setSubtitlePosition(n);draw();});
  connect(delay,&QDoubleSpinBox::valueChanged,pop,[=,this](double n){setSubtitleDelay(qRound(n*1000));timingText();});
  connect(style,&QCheckBox::toggled,pop,[this](bool on){cmd("set","sub-ass-override",on?"force":"scale");});
  connect(reset,&QPushButton::clicked,pop,[=]{size->setValue(85);pos->setValue(100);delay->setValue(0);style->setChecked(false);});
  draw();placePopup(pop,videoHost->mapToGlobal(QPoint(videoHost->width()-pop->sizeHint().width()/2-12,videoHost->height()-bar->height())));
  if(qEnvironmentVariableIsSet("MYVID_TEST_SUB_DIALOG"))QTimer::singleShot(100,pop,[=,this]{if(!sampleSubtitle->isVisible()){QCoreApplication::exit(9);return;}pos->setValue(100);int before=sampleSubtitle->y();size->setValue(150);pos->setValue(65);if(sampleSubtitle->y()>=before){QCoreApplication::exit(9);return;}sampleSubtitle->grab().save(qEnvironmentVariable("MYVID_TEST_SUB_DIALOG"));delay->setValue(0.2);style->setChecked(true);closeInline();});
 }
 void positionBar(){if(!bar)return;bar->setGeometry(0,qMax(0,videoHost->height()-bar->sizeHint().height()),videoHost->width(),bar->sizeHint().height());bar->raise();if(inlinePopup)inlinePopup->raise();if(video)video->blurStrip(bar->isVisible()?bar->height():0);int subPos=qMin(subtitlePosition,bar->isVisible()?qBound(50,100-qCeil(100.0*bar->height()/qMax(1,videoHost->height()))-2,100):100);if(subPos!=lastSubPos){lastSubPos=subPos;cmd("set","sub-pos",QString::number(subPos));}updateSample();}
 void resizeEvent(QResizeEvent* e)override{if(inlinePopup)closeInline();QMainWindow::resizeEvent(e);QTimer::singleShot(0,this,[this]{positionBar();});}
 void fullscreen(){bool enter=!isFullScreen();if(enter){setWindowState((windowState()&~Qt::WindowMinimized)|Qt::WindowFullScreen);showFullScreen();}else{hideTimer.stop();setWindowState(windowState()&~Qt::WindowFullScreen);showNormal();}if(fullButton)fullButton->icon(enter?"restore":"full");bar->show();positionBar();videoHost->unsetCursor();hideTimer.start(3000);}
 void changeEvent(QEvent* e)override{QMainWindow::changeEvent(e);if(e->type()==QEvent::WindowStateChange){if(fullButton)fullButton->icon(isFullScreen()?"restore":"full");QTimer::singleShot(0,this,[this]{positionBar();});}}
 bool canHideControls(){return video&&get("idle-active")!="yes"&&get("pause")!="yes"&&!get("path").isEmpty();}
 void reveal(){if(!bar->isVisible()){bar->show();positionBar();}videoHost->unsetCursor();hideTimer.start(3000);}
 void autoHide(){if(canHideControls()&&!bar->underMouse()&&!seeking&&!inlinePopup&&!QApplication::activePopupWidget()&&!QApplication::activeModalWidget()){bar->hide();positionBar();if(isFullScreen())videoHost->setCursor(Qt::BlankCursor);}else if(canHideControls())hideTimer.start(1000);}
 void filePanel(int kind){
  closeInline();reveal();
  auto dialog=new QFileDialog(this,kind==0?"Open media":kind==1?"Add audio tracks":"Add subtitle tracks",QSettings("myvid","myvid").value("lastDirectory",QDir::homePath()).toString());
  dialog->setAttribute(Qt::WA_DeleteOnClose);dialog->setFileMode(QFileDialog::ExistingFiles);dialog->setAcceptMode(QFileDialog::AcceptOpen);dialog->setWindowModality(Qt::WindowModal);
  if(kind==1)dialog->setNameFilter("Audio files (*.aac *.flac *.m4a *.mp3 *.ogg *.opus *.wav);;All files (*)");
  if(kind==2)dialog->setNameFilter("Subtitle files (*.srt *.ass *.ssa *.vtt *.sub *.sup);;All files (*)");
  connect(dialog,&QFileDialog::filesSelected,this,[this,kind,dialog](const QStringList& selected){if(selected.isEmpty())return;QSettings("myvid","myvid").setValue("lastDirectory",dialog->directory().absolutePath());if(!kind)open(selected.join("\n"));else for(int i=0;i<selected.size();++i)cmd(kind==1?"audio-add":"sub-add",selected[i],i==0?"select":"auto");});
  dialog->open();
  if(qEnvironmentVariableIsSet("MYVID_TEST_FILE_PANEL"))QTimer::singleShot(200,dialog,[this,dialog]{if(!dialog->isWindow()||!dialog->isVisible()){QCoreApplication::exit(10);return;}dialog->grab().save(qEnvironmentVariable("MYVID_TEST_FILE_PANEL"));dialog->reject();});
 }
 void files(){filePanel(0);}
 void addTracks(bool audio){filePanel(audio?1:2);}
 void addSub(){addTracks(false);}
 void setAudioDelay(int ms){audioDelayMs=qBound(-3600000,ms,3600000);cmd("set","audio-delay",QString::number(audioDelayMs/1000.0,'f',3));}
 void audioSettings(){auto pop=new QWidget(videoHost,Qt::Widget);pop->setAttribute(Qt::WA_DeleteOnClose);auto form=new QFormLayout(pop);auto delay=new QDoubleSpinBox;delay->setRange(-3600,3600);delay->setDecimals(3);delay->setSingleStep(0.1);delay->setSuffix(" s");delay->setValue(audioDelayMs/1000.0);form->addRow("Audio delay (positive = later)",delay);auto timing=new QLabel;auto explain=[=]{timing->setText(delay->value()==0?"In sync":QString("%1 ms %2 than video").arg(qAbs(qRound(delay->value()*1000))).arg(delay->value()<0?"earlier":"later"));};explain();form->addRow("",timing);auto reset=new QPushButton("Reset");form->addRow(reset);connect(delay,&QDoubleSpinBox::valueChanged,pop,[=,this](double n){setAudioDelay(qRound(n*1000));explain();});connect(reset,&QPushButton::clicked,delay,[delay]{delay->setValue(0);});placePopup(pop,QCursor::pos());}
 void updateLiveSubtitle(){
  if(!liveSubtitle)return;
  bool plain=false;
  for(auto entry:tracksSnapshot){auto t=entry.toObject();if(t.value("type")!="sub"||t.value("id").toVariant().toString()!=get("sid"))continue;auto codec=t.value("codec").toString();plain=codec=="subrip"||codec=="srt"||codec=="webvtt"||codec=="mov_text"||codec=="text";break;}
  if(video)video->setSeparateText(plain||get("sid")=="no"||get("sid").isEmpty());
  bool hidden=previewActive||plain;
  if(hidden!=backendSubtitleHidden){backendSubtitleHidden=hidden;cmd("set","sub-visibility",hidden?"no":"yes");}
  auto text=plain&&!previewActive?get("sub-text"):QString();
  if(text.isEmpty()){liveSubtitle->hide();return;}
  auto f=liveSubtitle->font();f.setPixelSize(qBound(12,qRound(videoHost->height()*0.035*subtitleScale),100));f.setBold(true);
  if(liveSubtitle->font()!=f)liveSubtitle->setFont(f);
  if(liveSubtitle->text()!=text)liveSubtitle->setText(text);
  liveSubtitle->setMaximumWidth(qMax(1,videoHost->width()-32));liveSubtitle->adjustSize();
  int bottom=videoHost->height()-(bar->isVisible()?bar->height():0)-8;
  liveSubtitle->move(qMax(0,(videoHost->width()-liveSubtitle->width())/2),qMax(0,qRound((bottom-liveSubtitle->height())*subtitlePosition/100.0)));
  if(!liveSubtitle->isVisible())liveSubtitle->show();
  liveSubtitle->raise();if(inlinePopup)inlinePopup->raise();
 }
 void updateSample(){
  if(!sampleSubtitle)return;
  bool active=inlinePopup&&inlinePopup->property("subtitleSettings").toBool();
  previewActive=active;updateLiveSubtitle();sampleSubtitle->setVisible(active);if(!active)return;
  auto f=sampleSubtitle->font();f.setPixelSize(qBound(12,qRound(videoHost->height()*0.035*subtitleScale),100));f.setBold(true);sampleSubtitle->setFont(f);
  sampleSubtitle->adjustSize();int bottom=videoHost->height()-(bar->isVisible()?bar->height():0)-8;
  int y=qMax(0,qRound((bottom-sampleSubtitle->height())*subtitlePosition/100.0));
  int center=videoHost->width()/2;if(inlinePopup&&inlinePopup->geometry().intersects(QRect(center-sampleSubtitle->width()/2,y,sampleSubtitle->width(),sampleSubtitle->height())))center=inlinePopup->x()/2;sampleSubtitle->move(qMax(0,center-sampleSubtitle->width()/2),y);sampleSubtitle->raise();if(inlinePopup)inlinePopup->raise();
 }
 void closeInline(){if(inlinePopup){auto p=inlinePopup;inlinePopup=nullptr;p->close();}if(video)video->blurPopup({});updateSample();hideTimer.start(3000);}
 void placePopup(QWidget* pop,QPoint anchor){

  closeInline();if(pop->parentWidget()!=videoHost||pop->isWindow())pop->setParent(videoHost,Qt::Widget);pop->setObjectName("frostPopup");pop->setAttribute(Qt::WA_StyledBackground);auto tint=palette().color(QPalette::Window);pop->setStyleSheet(QString(
   "QWidget#frostPopup{background:rgba(%1,%2,%3,165);border:1px solid rgba(128,128,128,65);border-radius:8px;}"
   "QWidget#frostPopup QFrame,QWidget#frostPopup QScrollArea,QWidget#frostPopup QAbstractItemView,QWidget#frostPopup QLineEdit,QWidget#frostPopup QAbstractSpinBox,QWidget#frostPopup QPlainTextEdit{background:transparent;border:0;}"
   "QWidget#frostPopup QPushButton{background:transparent;border:0;padding:6px 10px;border-radius:4px;}"
   "QWidget#frostPopup QPushButton:hover,QWidget#frostPopup QAbstractItemView::item:hover{background:rgba(128,128,128,45);}"
   "QWidget#frostPopup QPushButton:pressed,QWidget#frostPopup QAbstractItemView::item:selected{background:rgba(128,128,128,75);}"
   "QWidget#frostPopup QLineEdit:focus,QWidget#frostPopup QAbstractSpinBox:focus,QWidget#frostPopup QPlainTextEdit:focus{background:rgba(128,128,128,30);}"
   ).arg(tint.red()).arg(tint.green()).arg(tint.blue()));pop->adjustSize();
  reveal();auto a=videoHost->mapFromGlobal(anchor);pop->move(qBound(0,a.x()-pop->width()/2,qMax(0,videoHost->width()-pop->width())),qBound(0,qMin(a.y(),videoHost->height()-(bar->isVisible()?bar->height():0))-pop->height()-8,qMax(0,videoHost->height()-pop->height())));
  inlinePopup=pop;pop->show();pop->raise();if(video)video->blurPopup(pop->geometry());updateSample();
 }

 void tracks(QMenu* menu,const QString& type,const char* property){
  auto group=new QActionGroup(menu);group->setExclusive(true);
  auto current=get(property);auto off=menu->addAction("Disabled");off->setCheckable(true);off->setChecked(current=="no");group->addAction(off);connect(off,&QAction::triggered,this,[=,this]{cmd("set",property,"no");});
  for(auto entry:tracksSnapshot){auto obj=entry.toObject();auto read=[&](QString k){return obj.value(k).toVariant().toString();};if(read("type")!=type)continue;auto id=read("id"),label=read("title"),lang=read("lang"),codec=read("codec");if(label.isEmpty())label=type+" "+id;if(!lang.isEmpty())label+="  /  "+lang;if(!codec.isEmpty())label+="  /  "+codec;auto action=menu->addAction(label);action->setCheckable(true);action->setChecked(id==current);group->addAction(action);connect(action,&QAction::triggered,this,[=,this]{cmd("set",property,id);});}
 }
 void showMenuPanel(QMenu* menu,QPoint anchor,QMenu* root=nullptr){
  if(!root)root=menu;
  auto pop=new QWidget(videoHost,Qt::Widget);pop->setAttribute(Qt::WA_DeleteOnClose);auto layout=new QVBoxLayout(pop);layout->setContentsMargins(6,6,6,6);layout->setSpacing(2);
  if(menu!=root){auto back=new QPushButton("‹ Back");layout->addWidget(back);connect(back,&QPushButton::clicked,pop,[=,this]{showMenuPanel(root,anchor,root);});}
  auto scroll=new QScrollArea;scroll->setWidgetResizable(true);scroll->setFrameShape(QFrame::NoFrame);scroll->setStyleSheet("QScrollArea,QScrollArea>QWidget,QScrollArea>QWidget>QWidget{background:transparent;border:0;}");auto content=new QWidget;content->setAutoFillBackground(false);auto rows=new QVBoxLayout(content);rows->setContentsMargins(0,0,0,0);rows->setSpacing(2);
  for(auto action:menu->actions()){
   if(action->isSeparator()){auto line=new QFrame;line->setFrameShape(QFrame::HLine);rows->addWidget(line);continue;}
   auto button=new QPushButton(action->icon(),(action->isCheckable()?(action->isChecked()?"✓  ":"    "):"")+action->text()+(action->menu()?"  ›":""));button->setEnabled(action->isEnabled());button->setStyleSheet("text-align:left;");rows->addWidget(button);
   connect(button,&QPushButton::clicked,pop,[=,this]{if(action->menu()){showMenuPanel(action->menu(),anchor,root);return;}closeInline();action->trigger();});
  }
  rows->addStretch();scroll->setWidget(content);scroll->setMinimumWidth(250);scroll->setFixedHeight(qMin(content->sizeHint().height()+4,qMax(100,videoHost->height()-bar->height()-30)));layout->addWidget(scroll);
  // Transfer the menu tree before closing the previous panel.
  root->setParent(pop,Qt::Widget);root->hide();placePopup(pop,anchor);
 }
 void contextMenu(QPoint pos){
  auto rootMenu=new QMenu(this);auto& menu=*rootMenu;auto action=[&](QMenu* m,QString label,QString shortcut,std::function<void()> f){auto a=m->addAction(label);if(!shortcut.isEmpty())a->setShortcut(QKeySequence(shortcut));connect(a,&QAction::triggered,this,f);return a;};
  action(&menu,"Open files...","Ctrl+O",[this]{files();})->setIcon(QIcon::fromTheme("document-open"));action(&menu,"Open URLs...","Ctrl+V",[this]{paste();})->setIcon(QIcon::fromTheme("insert-link"));action(&menu,"Queue","Ctrl+P",[this]{queue();})->setIcon(QIcon::fromTheme("view-list-details"));menu.addSeparator();
  action(&menu,get("pause")=="yes"?"Play":"Pause","Space",[this]{togglePause();});
  auto speed=menu.addMenu(QIcon::fromTheme("speedometer"),"Playback speed");action(speed,"Global playback speed...","",[this]{speedSettings();});for(double rate:{0.5,0.8,1.0,1.2,1.5,2.0,2.5,3.0}){auto a=action(speed,QString::number(rate)+"x","",[=,this]{setSpeed(qRound(rate*10));});a->setCheckable(true);a->setChecked(qAbs(speedTenths/10.0-rate)<0.01);}
  auto audio=menu.addMenu(QIcon::fromTheme("audio-volume-high"),"Audio track");tracks(audio,"audio","aid");audio->addSeparator();action(audio,"Add audio tracks...","",[this]{addTracks(true);});action(audio,"Audio timing...","",[this]{audioSettings();});action(audio,"Mute / unmute","M",[this]{toggleMute();});
  auto sub=menu.addMenu(QIcon::fromTheme("media-view-subtitles"),"Subtitles");tracks(sub,"sub","sid");sub->addSeparator();action(sub,"Download subtitles...","",[this]{subtitles();});action(sub,"Add subtitle file...","",[this]{addSub();});action(sub,"Subtitle settings...","",[this]{subtitleSettings();});action(sub,"Reset subtitle delay","",[this]{setSubtitleDelay(0);});
  auto vid=menu.addMenu(QIcon::fromTheme("video-x-generic"),"Video track");tracks(vid,"video","vid");action(&menu,"Video adjustments...","",[this]{adjustments();})->setIcon(QIcon::fromTheme("configure"));
  ambientAction(&menu);themeMenu(menu.addMenu("Theme"));menu.addSeparator();action(&menu,isFullScreen()?"Exit fullscreen":"Fullscreen","F",[this]{fullscreen();})->setIcon(QIcon::fromTheme("view-fullscreen"));action(&menu,"Close player","Q",[this]{close();});showMenuPanel(rootMenu,pos);
  if(qEnvironmentVariableIsSet("MYVID_TEST_MENU"))QTimer::singleShot(150,this,[this]{if(inlinePopup){inlinePopup->grab().save(qEnvironmentVariable("MYVID_TEST_MENU"));closeInline();}});

 }
 bool eventFilter(QObject* o,QEvent* e)override{
  if(inlinePopup&&(o==video||o==videoHost)&&e->type()==QEvent::MouseButtonPress)closeInline();
  if(e->type()==QEvent::Wheel&&(o==video||o==videoHost||o==volume||o==bar||o==this)){
   auto w=static_cast<QWheelEvent*>(e);
   double lines=w->angleDelta().y()/120.0*QApplication::wheelScrollLines();
   if(w->angleDelta().isNull()&&!w->pixelDelta().isNull())lines=w->pixelDelta().y()/20.0;
   wheelRemainder+=lines;int delta=int(wheelRemainder);wheelRemainder-=delta;
   if(delta)changeVolume(volume->value()+delta);
   return true;
  }
  if((o==video||o==videoHost||o==this||o==detailed)&&(e->type()==QEvent::KeyPress||e->type()==QEvent::KeyRelease)){
   auto k=static_cast<QKeyEvent*>(e);
   if(k->key()==Qt::Key_Alt&&!k->isAutoRepeat()){
    if(e->type()==QEvent::KeyPress)altTap=true;else if(altTap){altTap=false;toggleMenus();}return true;
   }
   if(e->type()==QEvent::KeyPress)altTap=false;
  }
  if(o==video||o==videoHost){
   if(e->type()==QEvent::KeyPress&&handleKey(static_cast<QKeyEvent*>(e)))return true;
   if(e->type()==QEvent::MouseMove||e->type()==QEvent::Enter){reveal();}

   if(e->type()==QEvent::MouseButtonRelease&&static_cast<QMouseEvent*>(e)->button()==Qt::RightButton){contextMenu(static_cast<QMouseEvent*>(e)->globalPosition().toPoint());return true;}
   if(e->type()==QEvent::MouseButtonDblClick&&static_cast<QMouseEvent*>(e)->button()==Qt::LeftButton){fullscreen();return true;}
   if(e->type()==QEvent::ContextMenu){auto c=static_cast<QContextMenuEvent*>(e);if(c->reason()!=QContextMenuEvent::Mouse)contextMenu(c->globalPos());return true;}
  }
  return QMainWindow::eventFilter(o,e);
 }
 void keyPressEvent(QKeyEvent* e)override{if(handleKey(e))e->accept();else QMainWindow::keyPressEvent(e);}
 void open(const QString& s,bool forward=false){if(!s.trimmed().isEmpty()){status->setText("Opening...");if(!qEnvironmentVariableIsSet("MYVID_HEADLESS_TEST")){if(!video){video=new Video(static_cast<mpv_handle*>(my_handle(p)),videoHost);video->setAmbient(ambient);video->setMouseTracking(true);video->installEventFilter(this);videoHost->layout()->addWidget(video);}video->show();reveal();positionBar();bar->raise();(video?static_cast<QWidget*>(video):videoHost)->setFocus();video->prepare([this,s,forward]{my_open(p,s.toUtf8().constData(),forward);});}else my_open(p,s.toUtf8().constData(),forward);}}
 void paste(){
  auto pop=new QWidget(videoHost,Qt::Widget);pop->setAttribute(Qt::WA_DeleteOnClose);auto l=new QVBoxLayout(pop);l->addWidget(new QLabel("Open URLs"));auto text=new QPlainTextEdit(QApplication::clipboard()->text());text->setPlaceholderText("One URL per line");text->setMinimumSize(360,120);l->addWidget(text);auto forward=new QCheckBox("Force forward-only mode (normally auto-detected)");l->addWidget(forward);auto buttons=new QDialogButtonBox(QDialogButtonBox::Open|QDialogButtonBox::Cancel);l->addWidget(buttons);connect(buttons,&QDialogButtonBox::accepted,pop,[=,this]{auto urls=text->toPlainText();bool f=forward->isChecked();closeInline();open(urls,f);});connect(buttons,&QDialogButtonBox::rejected,pop,[this]{closeInline();});placePopup(pop,QCursor::pos());text->setFocus();
 }
 void queue(){
  if(inlinePopup&&inlinePopup->property("queue").toBool()){closeInline();return;}
  auto pop=new QWidget(videoHost,Qt::Widget);pop->setAttribute(Qt::WA_DeleteOnClose);pop->setProperty("queue",true);auto layout=new QVBoxLayout(pop);layout->addWidget(new QLabel("Queue"));auto list=new QListWidget;list->setMinimumSize(340,180);layout->addWidget(list);
  for(auto entry:playlistSnapshot){auto obj=entry.toObject();auto title=obj.value("title").toString();if(title.isEmpty())title=obj.value("filename").toString();list->addItem(title);}
  list->setCurrentRow(get("playlist-pos").toInt());connect(list,&QListWidget::itemClicked,pop,[this,list](QListWidgetItem* item){cmd("playlist-play-index",QString::number(list->row(item)));closeInline();});placePopup(pop,queueButton?queueButton->mapToGlobal(QPoint(queueButton->width()/2,0)):QCursor::pos());
 }
 void adjustments(){
  if(effectPopup){closeInline();return;}
  auto pop=new QWidget(videoHost,Qt::Widget);effectPopup=pop;pop->setAttribute(Qt::WA_DeleteOnClose);auto form=new QFormLayout(pop);form->setContentsMargins(12,12,12,12);
  for(auto k:{"brightness","contrast","saturation","gamma","hue"}){
   auto slider=new QSlider(Qt::Horizontal);slider->setRange(-100,100);slider->setMinimumWidth(180);slider->setValue(pendingEffects.value(k,get(k).toInt()));
   auto value=new QLabel(QString::number(slider->value()));value->setFixedWidth(36);auto reset=new QPushButton("Reset");
   auto row=new QWidget;auto h=new QHBoxLayout(row);h->setContentsMargins(0,0,0,0);h->addWidget(slider);h->addWidget(value);h->addWidget(reset);
   connect(slider,&QSlider::valueChanged,pop,[this,k,value](int n){value->setText(QString::number(n));pendingEffects[k]=n;if(!effectTimer.isActive())effectTimer.start();});
   connect(reset,&QPushButton::clicked,slider,[slider]{slider->setValue(0);});
   auto label=QString(k);label[0]=label[0].toUpper();form->addRow(label,row);
  }
  placePopup(pop,tuneButton?tuneButton->mapToGlobal(QPoint(tuneButton->width()/2,0)):QCursor::pos());
 }

 void subtitles(){
  auto pop=new QWidget(videoHost,Qt::Widget);pop->setAttribute(Qt::WA_DeleteOnClose);auto l=new QVBoxLayout(pop);auto form=new QFormLayout;l->addWidget(new QLabel("Download subtitles"));l->addLayout(form);
  auto query=new QLineEdit;auto lang=new QLineEdit("en");auto season=new QLineEdit;auto episode=new QLineEdit;auto hi=new QCheckBox("Include hearing-impaired");query->setPlaceholderText("Automatic: file hash, then name");form->addRow("Title",query);form->addRow("Languages",lang);form->addRow("Season",season);form->addRow("Episode",episode);form->addRow(hi);
  auto search=new QPushButton("Search");auto download=new QPushButton("Download selected");auto account=new QPushButton("Account");auto results=new QListWidget;results->setMinimumSize(420,140);auto message=new QLabel;message->setWordWrap(true);auto actions=new QHBoxLayout;actions->addWidget(search);actions->addWidget(account);l->addLayout(actions);l->addWidget(results);l->addWidget(download);l->addWidget(message);
  const QString path=get("subtitle-source"),original=get("path");auto watcher=new QFutureWatcher<QString>(pop);auto down=new QFutureWatcher<QString>(pop);download->setEnabled(false);
  connect(account,&QPushButton::clicked,pop,[this]{
   auto a=new QWidget(videoHost,Qt::Widget);a->setAttribute(Qt::WA_DeleteOnClose);auto fields=new QFormLayout(a);auto key=new QLineEdit;auto user=new QLineEdit;auto password=new QLineEdit;key->setEchoMode(QLineEdit::Password);password->setEchoMode(QLineEdit::Password);fields->addRow("API key",key);fields->addRow("Username",user);fields->addRow("Password",password);auto note=new QLabel("Credentials are kept in memory for this session only.");fields->addRow(note);auto sign=new QPushButton("Apply / Sign in");fields->addRow(sign);auto login=new QFutureWatcher<QString>(a);
   connect(sign,&QPushButton::clicked,a,[=]{sign->setEnabled(false);note->setText("Connecting...");auto k=key->text(),u=user->text(),pw=password->text();password->clear();key->clear();login->setFuture(QtConcurrent::run([=]{return take(my_sub_configure(k.toUtf8().constData(),u.toUtf8().constData(),pw.toUtf8().constData()));}));});
   connect(login,&QFutureWatcher<QString>::finished,a,[=,this]{sign->setEnabled(true);auto v=QJsonDocument::fromJson(login->result().toUtf8()).object();if(v.contains("error"))note->setText(v.value("error").toString());else subtitles();});placePopup(a,QCursor::pos());
  });
  connect(search,&QPushButton::clicked,pop,[=]{search->setEnabled(false);download->setEnabled(false);results->clear();message->setText("Searching...");auto q=query->text(),la=lang->text(),s=season->text(),e=episode->text();bool h=hi->isChecked();watcher->setFuture(QtConcurrent::run([=]{return take(my_sub_search(path.toUtf8().constData(),q.toUtf8().constData(),la.toUtf8().constData(),s.toUtf8().constData(),e.toUtf8().constData(),h));}));});
  connect(watcher,&QFutureWatcher<QString>::finished,pop,[=]{search->setEnabled(true);auto obj=QJsonDocument::fromJson(watcher->result().toUtf8()).object();message->setText(obj.value("error").toString());for(auto v:obj.value("data").toArray()){auto a=v.toObject().value("attributes").toObject();for(auto f:a.value("files").toArray()){auto file=f.toObject();auto item=new QListWidgetItem(a.value("language").toString()+" | "+file.value("file_name").toString(),results);item->setData(Qt::UserRole,QString::number(file.value("file_id").toInteger()));}}if(results->count()){results->setCurrentRow(0);download->setEnabled(true);}else if(message->text().isEmpty())message->setText("No results");});
  connect(download,&QPushButton::clicked,pop,[=]{if(!results->currentItem())return;auto id=results->currentItem()->data(Qt::UserRole).toString();download->setEnabled(false);message->setText("Downloading...");down->setFuture(QtConcurrent::run([=]{return take(my_sub_download(id.toUtf8().constData()));}));});
  connect(down,&QFutureWatcher<QString>::finished,pop,[=,this]{download->setEnabled(true);auto obj=QJsonDocument::fromJson(down->result().toUtf8()).object();auto file=obj.value("path").toString();if(!file.isEmpty()&&get("path")==original){cmd("sub-add",file,"select");message->setText("Downloaded and selected");}else message->setText(file.isEmpty()?obj.value("error").toString():"Downloaded; media changed");});
  placePopup(pop,QCursor::pos());QTimer::singleShot(0,pop,[search]{search->click();});
 }
 static QString stamp(double t){int n=qMax(0,int(t));return n>=3600?QString("%1:%2:%3").arg(n/3600).arg(n/60%60,2,10,QChar('0')).arg(n%60,2,10,QChar('0')):QString("%1:%2").arg(n/60).arg(n%60,2,10,QChar('0'));}
 void tick(){auto h=static_cast<mpv_handle*>(my_handle(p));for(;;){auto e=mpv_wait_event(h,0);if(e->event_id==MPV_EVENT_NONE)break;if(e->event_id==MPV_EVENT_PROPERTY_CHANGE){auto v=static_cast<mpv_event_property*>(e->data);if(v->format==MPV_FORMAT_NODE&&v->data){auto a=nodeJson(*static_cast<mpv_node*>(v->data)).toArray();if(QByteArray(v->name)=="track-list")tracksSnapshot=a;else if(QByteArray(v->name)=="playlist")playlistSnapshot=a;}else properties[v->name]=v->format==MPV_FORMAT_STRING&&v->data?QString::fromUtf8(*static_cast<char**>(v->data)):QString();}if(e->event_id==MPV_EVENT_FILE_LOADED){reveal();my_loaded(p);if(video)video->resetAmbient();setSubtitleDelay(0);setAudioDelay(0);cmd("set","sub-scale",QString::number(subtitleScale));lastSubPos=-1;positionBar();}}if(!canHideControls()&&bar->isHidden())reveal();updateLiveSubtitle();refreshMedia();auto msg=take(my_poll(p));if(video)video->videoSize(QSize(get("video-out-params/w").toInt(),get("video-out-params/h").toInt()),get("video-out-params/aspect").toDouble());auto title=get("media-title");auto caption=title.isEmpty()?QString("myvid"):title+" / myvid";if(windowTitle()!=caption)setWindowTitle(caption);auto label=title.isEmpty()?QString("Ready to play"):titleLabel->fontMetrics().elidedText(title,Qt::ElideRight,qMax(80,titleLabel->width()));if(titleLabel->text()!=label)titleLabel->setText(label);auto pos=get("time-pos").toDouble(),dur=get("duration").toDouble();seek->setDuration(dur);if(!seeking&&(!seekIntent.isValid()||seekIntent.elapsed()>400)){QSignalBlocker b(seek);seek->setValue(dur>0?int(pos/dur*10000):0);}auto clock=stamp(seekIntent.isValid()&&seekIntent.elapsed()<=400?seek->value()*dur/10000:pos)+" / "+stamp(dur);if(time->text()!=clock)time->setText(clock);if(!pauseIntent.isValid()||pauseIntent.elapsed()>300)play->icon(get("pause")=="yes"||get("idle-active")=="yes"?"play":"pause");if(!muteIntent.isValid()||muteIntent.elapsed()>300)mute->icon(get("mute")=="yes"?"mute":"volume");seek->setCached(dur>0?int(qMin(dur,get("demuxer-cache-time").toDouble())/dur*10000):0);if(!volumeIntent.isValid()||volumeIntent.elapsed()>300){QSignalBlocker b(volume);volume->setValue(int(get("volume").toDouble()));volume->setToolTip(QString("Volume: %1%").arg(volume->value()));}auto state=msg.isEmpty()?get("hwdec-current")+"  "+QString::number(speedTenths/10.0,'f',1)+"x":msg;if(status->text()!=state)status->setText(state);if(mediaBus)mediaBus->publish();}
public:
 Window(void* p,DesktopTheme& theme):theme(theme),p(p){setWindowTitle("myvid");resize(960,600);auto root=new QWidget;auto layout=new QVBoxLayout(root);layout->setContentsMargins(0,0,0,0);layout->setSpacing(0);ambient=QSettings("myvid","myvid").value("ambient",true).toBool();cmd("set","sub-use-margins",ambient?"no":"yes");videoHost=new QWidget;videoHost->setObjectName("videoHost");videoHost->setStyleSheet("QWidget#videoHost{background:black}");auto videoLayout=new QVBoxLayout(videoHost);videoLayout->setContentsMargins(0,0,0,0);videoHost->setMinimumSize(320,180);videoHost->setFocusPolicy(Qt::StrongFocus);layout->addWidget(videoHost,1);sampleSubtitle=new QLabel("Sample subtitle",videoHost);sampleSubtitle->setStyleSheet("color:white;background:rgba(0,0,0,170);padding:3px 8px;border-radius:3px;");sampleSubtitle->setAttribute(Qt::WA_TransparentForMouseEvents);sampleSubtitle->hide();liveSubtitle=new QLabel(videoHost);liveSubtitle->setTextFormat(Qt::PlainText);liveSubtitle->setAlignment(Qt::AlignCenter);liveSubtitle->setWordWrap(true);liveSubtitle->setStyleSheet("color:white;background:rgba(0,0,0,170);padding:3px 8px;border-radius:3px;");liveSubtitle->setAttribute(Qt::WA_TransparentForMouseEvents);liveSubtitle->hide();bar=new FrostBar(videoHost);bar->setObjectName("transport");auto controls=new QVBoxLayout(bar);controls->setContentsMargins(16,8,16,10);controls->setSpacing(3);
  auto meta=new QHBoxLayout;titleLabel=new QLabel("Ready to play");titleLabel->setObjectName("mediaTitle");titleLabel->setMinimumWidth(0);titleLabel->setSizePolicy(QSizePolicy::Ignored,QSizePolicy::Preferred);meta->addWidget(titleLabel,1);status=new QLabel;status->setObjectName("status");meta->addWidget(status);controls->addLayout(meta);
  seek=new Timeline;controls->addWidget(seek);auto row=new QHBoxLayout;row->setSpacing(4);controls->addLayout(row);
  auto button=[&](QString icon,QString tip,std::function<void()> f){auto b=new IconButton(icon,tip);row->addWidget(b);connect(b,&QAbstractButton::clicked,this,f);return b;};
  button("open","Open files",[this]{files();});button("link","Open URLs (Ctrl+V)",[this]{paste();});button("prev","Previous",[this]{cmd("playlist-prev","force");});play=button("play","Play / pause (Space)",[this]{togglePause();});button("next","Next",[this]{cmd("playlist-next","force");});time=new QLabel("0:00 / 0:00");time->setObjectName("time");row->addWidget(time);row->addStretch();
  mute=button("volume","Mute / unmute (M)",[this]{toggleMute();});volume=new QSlider(Qt::Horizontal);volume->setRange(0,200);volume->setValue(100);volume->setToolTip("Volume: 100%");volume->installEventFilter(this);bar->installEventFilter(this);volume->setFixedWidth(78);volume->setFocusPolicy(Qt::NoFocus);row->addWidget(volume);
  queueButton=button("queue","Queue",[this]{queue();});button("sub","Subtitles",[this]{auto m=new QMenu(this);tracks(m,"sub","sid");m->addSeparator();m->addAction("Subtitle settings...",this,[this]{subtitleSettings();});m->addAction("Download subtitles...",this,[this]{subtitles();});m->addAction("Add subtitle file...",this,[this]{addSub();});showMenuPanel(m,QCursor::pos());});tuneButton=button("tune","Video adjustments",[this]{adjustments();});fullButton=button("full","Fullscreen (F)",[this]{fullscreen();});auto more=button("more","More options",[this]{contextMenu(QCursor::pos());});Q_UNUSED(more);
  effectTimer.setSingleShot(true);effectTimer.setInterval(16);connect(&effectTimer,&QTimer::timeout,this,[this]{auto batch=std::exchange(pendingEffects,{});for(auto i=batch.begin();i!=batch.end();++i)cmd("set",i.key().constData(),QString::number(i.value()));});setCentralWidget(root);bar->show();QTimer::singleShot(0,this,[this]{positionBar();});videoHost->setMouseTracking(true);hideTimer.setSingleShot(true);connect(&hideTimer,&QTimer::timeout,this,[this]{autoHide();});
  connect(seek,&QSlider::sliderPressed,this,[this]{seeking=true;});connect(seek,&QSlider::sliderReleased,this,[this]{seeking=false;seekIntent.start();cmd("seek",QString::number(seek->value()/100.0),"absolute-percent+exact");});connect(seek,&QSlider::actionTriggered,this,[this](int action){if(!seeking&&action!=QAbstractSlider::SliderMove){seekIntent.start();cmd("seek",QString::number(seek->sliderPosition()/100.0),"absolute-percent+exact");}});connect(volume,&QSlider::valueChanged,this,[this](int n){changeVolume(n);});
  if(!qEnvironmentVariableIsSet("MYVID_HEADLESS_TEST")){auto prefs=QSettings("myvid","myvid");audioSpeed=qBound(1,prefs.value("audioSpeed",10).toInt(),100);videoSpeed=qBound(1,prefs.value("videoSpeed",10).toInt(),100);if(qEnvironmentVariableIsSet("MYVID_TEST_NO_PREFS"))audioSpeed=videoSpeed=10;speedTenths=videoSpeed;subtitlePosition=qBound(0,prefs.value("subtitlePosition",100).toInt(),100);subtitleScale=qBound(0.25,prefs.value("subtitleScale",0.85).toDouble(),4.0);}cmd("set","sub-scale",QString::number(subtitleScale));setupMenus();videoHost->installEventFilter(this);installEventFilter(this);if(detailed)detailed->installEventFilter(this);
  speedTimer.setSingleShot(true);connect(&speedTimer,&QTimer::timeout,this,[this]{if(qAbs(get("speed").toDouble()-speedTenths/10.0)>0.01){cmd("set","speed",QString::number(speedTenths/10.0,'f',1));if(--speedRetries>0)speedTimer.start(180);}});for(auto k:{"brightness","contrast","gamma","hue","aid","audio-codec","audio-delay","audio-pitch-correction","demuxer-cache-time","duration","hwdec-current","idle-active","media-title","mute","path","pause","playlist-count","playlist-pos","saturation","sid","speed","sub-ass-override","sub-delay","sub-pos","sub-scale","sub-text","time-pos","track-list/count","vid","video-out-params/aspect","video-out-params/h","video-out-params/w","video-params/w","volume"}){properties.insert(k,{});mpv_observe_property(static_cast<mpv_handle*>(my_handle(p)),0,k,MPV_FORMAT_STRING);}for(auto k:{"track-list","playlist"})mpv_observe_property(static_cast<mpv_handle*>(my_handle(p)),0,k,MPV_FORMAT_NODE);setAcceptDrops(true);connect(&timer,&QTimer::timeout,this,[this]{tick();});timer.start(50);videoHost->setFocus();
  if(!qEnvironmentVariableIsSet("MYVID_HEADLESS_TEST"))QTimer::singleShot(0,this,[this]{mediaBus=new MediaBus([this](const char* k){return get(k);},[this](const char* a,QString b,QString c){if(QByteArray(a)=="open"){initial({b});return;}if(QByteArray(a)=="set"&&b=="speed"){setSpeed(qRound(c.toDouble()*10));return;}if(QByteArray(a)=="set"&&b=="volume"){changeVolume(qRound(c.toDouble()));return;}cmd(a,b,c);},[this]{showNormal();raise();activateWindow();},[this]{close();},this);});
 }
 void dragEnterEvent(QDragEnterEvent* e)override{if(e->mimeData()->hasUrls()||e->mimeData()->hasText())e->acceptProposedAction();}
 void dropEvent(QDropEvent* e)override{QStringList s;for(auto u:e->mimeData()->urls())s<< (u.isLocalFile()?u.toLocalFile():u.toString());open(s.isEmpty()?e->mimeData()->text():s.join("\n"));e->acceptProposedAction();}
 void initial(const QStringList& s){QStringList paths;for(const auto& arg:s){QUrl url(arg);paths<< (url.isLocalFile()?url.toLocalFile():arg);}open(paths.join("\n"));}
 void testKey(int k){QKeyEvent press(QEvent::KeyPress,k,Qt::NoModifier);eventFilter(video?static_cast<QWidget*>(video):videoHost,&press);}
 void selftest(const QString& file){
  QKeyEvent altDown(QEvent::KeyPress,Qt::Key_Alt,Qt::AltModifier),altUp(QEvent::KeyRelease,Qt::Key_Alt,Qt::NoModifier);
  eventFilter(video?static_cast<QWidget*>(video):videoHost,&altDown);eventFilter(video?static_cast<QWidget*>(video):videoHost,&altUp);bool shown=bool(inlinePopup);
  eventFilter(video?static_cast<QWidget*>(video):videoHost,&altDown);eventFilter(video?static_cast<QWidget*>(video):videoHost,&altUp);
  if(!shown||inlinePopup){QCoreApplication::exit(4);return;}
  open(file);
  auto elapsed=new QElapsedTimer;elapsed->start();
  auto check=new QTimer(this);
  connect(check,&QTimer::timeout,this,[this,check,elapsed]{
   double pos=get("time-pos").toDouble();
   if(pos>0.5&&get("video-params/w").toInt()>0){
    if(get("sid")=="no"||get("sid").isEmpty())testKey(Qt::Key_J);
    setSpeed(10);QElapsedTimer inputLatency;inputLatency.start();testKey(Qt::Key_D);testKey(Qt::Key_D);testKey(Qt::Key_D);testKey(Qt::Key_S);testKey(Qt::Key_D);if(!status->text().endsWith("1.3x")){QCoreApplication::exit(5);return;}fprintf(stderr,"Immediate speed UI: %lld us for five inputs\n",static_cast<long long>(inputLatency.nsecsElapsed()/1000));testKey(Qt::Key_BracketRight);testKey(Qt::Key_BracketRight);
    auto wasMuted=get("mute");testKey(Qt::Key_M);if(get("mute")==wasMuted){QCoreApplication::exit(11);return;}testKey(Qt::Key_M);if(get("mute")!=wasMuted){QCoreApplication::exit(11);return;}
    testKey(Qt::Key_Backspace);if(speedTenths!=10){QCoreApplication::exit(11);return;}testKey(Qt::Key_Plus);testKey(Qt::Key_Minus);if(speedTenths!=10){QCoreApplication::exit(11);return;}setSpeed(13);
    testKey(Qt::Key_Down);testKey(Qt::Key_Up);
    changeVolume(100);QWheelEvent wheel(QPointF(10,10),QPointF(10,10),QPoint(),QPoint(0,240),Qt::NoButton,Qt::NoModifier,Qt::NoScrollPhase,false);eventFilter(video?static_cast<QWidget*>(video):videoHost,&wheel);
    if(volume->value()!=qMin(200,100+2*QApplication::wheelScrollLines())){QCoreApplication::exit(6);return;}
    changeVolume(250);if(volume->value()!=200){QCoreApplication::exit(6);return;}if(qEnvironmentVariableIsSet("MYVID_HEADLESS_TEST")){setSubtitleScale(1.5);setSubtitlePosition(65);}
    setAudioDelay(250);cmd("set","saturation","15");cmd("seek","2","absolute+exact");speedRetries=5;speedTimer.start(100);
    check->stop();
    if(qEnvironmentVariableIsSet("MYVID_TEST_EXTERNAL_AUDIO"))cmd("audio-add",qEnvironmentVariable("MYVID_TEST_EXTERNAL_AUDIO"),"select");
    if(qEnvironmentVariableIsSet("MYVID_TEST_EXTERNAL_SUB"))cmd("sub-add",qEnvironmentVariable("MYVID_TEST_EXTERNAL_SUB"),"select");
    if(qEnvironmentVariableIsSet("MYVID_TEST_AUTOHIDE")){if(!canHideControls()){QCoreApplication::exit(12);return;}bar->hide();positionBar();reveal();if(!bar->isVisible()){QCoreApplication::exit(12);return;}}
    if(qEnvironmentVariableIsSet("MYVID_TEST_POPUP")){fullButton->click();QTimer::singleShot(200,this,[this]{fprintf(stderr,"Fullscreen state: %d\n",isFullScreen());if(!isFullScreen()){QCoreApplication::exit(7);return;}fullButton->click();QTimer::singleShot(250,this,[this]{tuneButton->click();QTimer::singleShot(150,this,[this]{if(!effectPopup||!effectPopup->isVisible()){QCoreApplication::exit(8);return;}grab().save(qEnvironmentVariable("MYVID_TEST_POPUP"));closeInline();});});});}
    if(qEnvironmentVariableIsSet("MYVID_TEST_FILE_PANEL"))QTimer::singleShot(1200,this,[this]{files();});
    if(qEnvironmentVariableIsSet("MYVID_TEST_SUB_DIALOG")){if(qEnvironmentVariableIsSet("MYVID_TEST_POPUP"))QTimer::singleShot(750,this,[this]{subtitleSettings();});else subtitleSettings();}
    if(qEnvironmentVariableIsSet("MYVID_TEST_SCREENSHOT")){grab().save(qEnvironmentVariable("MYVID_TEST_SCREENSHOT"));}
    if(qEnvironmentVariableIsSet("MYVID_TEST_FILE_PANEL"))files();
    if(qEnvironmentVariableIsSet("MYVID_TEST_MENU"))contextMenu(videoHost->mapToGlobal(QPoint(300,400)));
    QTimer::singleShot(1800,this,[this,elapsed]{
     bool externalAudio=false,externalSub=false;for(auto v:tracksSnapshot){auto o=v.toObject();if(o.value("external").toBool()){externalAudio|=o.value("type")=="audio";externalSub|=o.value("type")=="sub";}}bool singleWindow=true;for(auto w:QApplication::topLevelWidgets())if(w!=this&&w->isVisible())singleWindow=false;bool ok=singleWindow&&(!qEnvironmentVariableIsSet("MYVID_TEST_FRAME")||(video&&video->testPresentation()))&&(!qEnvironmentVariableIsSet("MYVID_TEST_EXTERNAL_AUDIO")||externalAudio)&&(!qEnvironmentVariableIsSet("MYVID_TEST_EXTERNAL_SUB")||externalSub)&&(!qEnvironmentVariableIsSet("MYVID_TEST_PLAYLIST_COUNT")||get("playlist-count").toInt()==qEnvironmentVariableIntValue("MYVID_TEST_PLAYLIST_COUNT"))&&(!qEnvironmentVariableIsSet("MYVID_TEST_SUB_DIALOG")||(get("sub-ass-override")=="force"&&qAbs(get("sub-scale").toDouble()-1.5)<0.01&&get("sub-pos").toDouble()==65))&&get("time-pos").toDouble()>2&&qAbs(get("speed").toDouble()-1.3)<0.01&&qAbs(get("sub-delay").toDouble()-0.2)<0.001&&(!qEnvironmentVariableIsSet("MYVID_HEADLESS_TEST")||(qAbs(get("sub-scale").toDouble()-1.5)<0.01&&get("sub-pos").toDouble()==65))&&get("saturation").toDouble()==15&&qAbs(get("audio-delay").toDouble()-0.25)<0.001&&get("volume").toDouble()==(qEnvironmentVariableIsSet("MYVID_QUIET_TEST")?5:200)&&get("audio-pitch-correction")=="yes"&&get("sid")!="no"&&!get("sid").isEmpty();
     fprintf(stderr,"SELFTEST %d position=%s hwdec=%s video=%s audio=%s subtitle=%s speed=%s delay=%s saturation=%s pitch=%s\n",ok,qPrintable(get("time-pos")),qPrintable(get("hwdec-current")),qPrintable(get("video-params/w")),qPrintable(get("audio-codec")),qPrintable(get("sid")),qPrintable(get("speed")),qPrintable(get("sub-delay")),qPrintable(get("saturation")),qPrintable(get("audio-pitch-correction")));
     delete elapsed;QCoreApplication::exit(ok?0:2);
    });
   }else if(elapsed->elapsed()>15000){fprintf(stderr,"SELFTEST timeout path=%s idle=%s video=%s\n",qPrintable(get("path")),qPrintable(get("idle-active")),qPrintable(get("video-params/w")));check->stop();delete elapsed;QCoreApplication::exit(3);}
  });check->start(100);
 }
};
int main(int argc,char** argv){if(argc==3&&QByteArray(argv[1])=="--self-test"&&!qEnvironmentVariableIsSet("MYVID_HEADLESS_TEST")){qputenv("MYVID_QUIET_TEST","1");qputenv("MYVID_TEST_NO_PREFS","1");}QElapsedTimer startup;startup.start();QApplication app(argc,argv);
#ifdef MYVID_NATIVE
 if(argc==3&&QByteArray(argv[1])=="--native-preview"){NativePreview preview(QString::fromLocal8Bit(argv[2]));preview.show();return QApplication::exec();}
#endif
auto mark=[&](const char* name){if(qEnvironmentVariableIsSet("MYVID_STARTUP_PROFILE"))fprintf(stderr,"%s: %lld ms\n",name,static_cast<long long>(startup.elapsed()));};mark("Qt application");std::setlocale(LC_NUMERIC,"C");app.setApplicationName("myvid");app.setDesktopFileName("myvid");app.setWindowIcon(QIcon(":/myvid.svg"));DesktopTheme theme;mark("Theme");app.setStyleSheet(R"(
QWidget#transport{border-top:1px solid palette(mid)}
QLabel#mediaTitle{font-weight:600}
QLabel#status,QLabel#time{color:palette(window-text)}
QLabel#time{padding-left:8px}
QPushButton{background:palette(button);color:palette(button-text);border:1px solid palette(mid);border-radius:5px;padding:7px 12px}
QPushButton:hover{background:palette(midlight)} QPushButton:pressed,QPushButton:default{background:palette(highlight);color:palette(highlighted-text)}
QLineEdit,QPlainTextEdit,QListWidget{background:palette(base);color:palette(text);border:1px solid palette(mid);border-radius:5px;padding:6px;selection-background-color:palette(highlight)}
QMenu{background:palette(window);color:palette(window-text);border:1px solid palette(mid);padding:5px}
QMenu::item{padding:7px 28px 7px 12px;border-radius:4px} QMenu::item:selected{background:palette(highlight);color:palette(highlighted-text)} QMenu::separator{height:1px;background:palette(mid);margin:5px 8px}
QSlider::groove:horizontal{height:4px;background:palette(mid);border-radius:2px}
QSlider::sub-page:horizontal{background:palette(highlight);border-radius:2px}
QSlider::handle:horizontal{background:palette(window-text);width:10px;margin:-3px 0;border-radius:5px}
)");void* p=my_new();mark("Backend");if(!p)return 1;int rc;{Window w(p,theme);mark("Widgets");if(!qEnvironmentVariableIsSet("MYVID_HEADLESS_TEST")||qEnvironmentVariableIsSet("MYVID_TEST_SUB_DIALOG")||qEnvironmentVariableIsSet("MYVID_TEST_MENU")||qEnvironmentVariableIsSet("MYVID_TEST_FILE_PANEL"))w.show();if(qEnvironmentVariableIsSet("MYVID_STARTUP_PROFILE"))fprintf(stderr,"Window show returned: %lld ms\n",static_cast<long long>(startup.elapsed()));QTimer::singleShot(16,&w,[&]{if(app.arguments().size()==3&&app.arguments()[1]=="--self-test")w.selftest(app.arguments()[2]);else w.initial(app.arguments().mid(1));});QTimer latency;QElapsedTimer latencyClock;qint64 worst=0,total=0;int samples=0;if(qEnvironmentVariableIsSet("MYVID_UI_PROFILE")){latency.setTimerType(Qt::PreciseTimer);latency.setInterval(10);latencyClock.start();QObject::connect(&latency,&QTimer::timeout,&w,[&]{auto delta=latencyClock.restart();auto late=qMax<qint64>(0,delta-10);worst=qMax(worst,late);total+=late;++samples;});latency.start();}rc=app.exec();if(samples)fprintf(stderr,"UI timer lateness: mean %.2f ms, max %lld ms, samples %d\n",double(total)/samples,static_cast<long long>(worst),samples);}my_drop(p);return rc;}
