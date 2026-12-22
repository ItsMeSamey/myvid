#include <QtWidgets>
#include <QOpenGLWidget>
#include <QOpenGLContext>
#include <QOpenGLFunctions>
#include <QtConcurrent>
#include <mpv/client.h>
#include <mpv/render_gl.h>
#include <functional>
#include <clocale>
extern "C" {
void* my_new(); void* my_handle(void*); void my_drop(void*);
int my_cmd(void*,const char*,const char*,const char*);
char* my_prop(void*,const char*); void my_free(char*);
void my_open(void*,const char*,bool); char* my_poll(void*);
char* my_sub_search(const char*,const char*,const char*,const char*,const char*,bool);
char* my_sub_download(const char*);
}
static QString take(char* p){QString s=QString::fromUtf8(p);my_free(p);return s;}
class Video:public QOpenGLWidget{
 mpv_handle* h; mpv_render_context* render=nullptr;
 static void* proc(void*,const char* n){return reinterpret_cast<void*>(QOpenGLContext::currentContext()->getProcAddress(n));}
 static void updated(void* p){QMetaObject::invokeMethod(static_cast<Video*>(p),[p]{static_cast<Video*>(p)->update();},Qt::QueuedConnection);}
public:
 Video(mpv_handle* h,QWidget* parent=nullptr):QOpenGLWidget(parent),h(h){setMinimumSize(320,180);setFocusPolicy(Qt::StrongFocus);}
 ~Video(){if(render){makeCurrent();mpv_render_context_set_update_callback(render,nullptr,nullptr);mpv_render_context_free(render);doneCurrent();}}
 void initializeGL() override{
  mpv_opengl_init_params gl{proc,nullptr};
  mpv_render_param params[]={{MPV_RENDER_PARAM_API_TYPE,(void*)MPV_RENDER_API_TYPE_OPENGL},{MPV_RENDER_PARAM_OPENGL_INIT_PARAMS,&gl},{MPV_RENDER_PARAM_INVALID,nullptr}};
  if(mpv_render_context_create(&render,h,params)<0){qWarning("Cannot initialize mpv OpenGL renderer");return;}
  mpv_render_context_set_update_callback(render,updated,this);
 }
 void paintGL() override{
  if(!render){auto f=context()->functions();f->glClearColor(0,0,0,1);f->glClear(GL_COLOR_BUFFER_BIT);return;}
  mpv_opengl_fbo fbo{int(defaultFramebufferObject()),int(width()*devicePixelRatioF()),int(height()*devicePixelRatioF()),0};int flip=1;
  mpv_render_param params[]={{MPV_RENDER_PARAM_OPENGL_FBO,&fbo},{MPV_RENDER_PARAM_FLIP_Y,&flip},{MPV_RENDER_PARAM_INVALID,nullptr}};
  mpv_render_context_render(render,params);
 }
};
class Window:public QMainWindow{
 void* p;Video* video;QSlider *seek,*volume;QLabel *time,*status;QPushButton *play;QWidget* bar;QTimer timer;bool seeking=false;
 QString get(const char* k){return take(my_prop(p,k));}
 void cmd(const char* a,const QString& b={},const QString& c={}){my_cmd(p,a,b.toUtf8().constData(),c.toUtf8().constData());}
 void key(const QKeySequence& seq,std::function<void()> f){auto s=new QShortcut(seq,this);connect(s,&QShortcut::activated,this,f);}
 void open(const QString& s,bool forward=false){if(!s.trimmed().isEmpty())my_open(p,s.toUtf8().constData(),forward);}
 void paste(){QDialog d(this);d.setWindowTitle("Open URLs");QVBoxLayout l(&d);QPlainTextEdit text(QApplication::clipboard()->text());text.setPlaceholderText("One URL per line");QCheckBox forward("Forward-only source (keep connection alive)");QDialogButtonBox buttons(QDialogButtonBox::Open|QDialogButtonBox::Cancel);l.addWidget(&text);l.addWidget(&forward);l.addWidget(&buttons);connect(&buttons,&QDialogButtonBox::accepted,&d,&QDialog::accept);connect(&buttons,&QDialogButtonBox::rejected,&d,&QDialog::reject);d.resize(560,240);if(d.exec())open(text.toPlainText(),forward.isChecked());}
 void adjustments(){QDialog d(this);d.setWindowTitle("Video adjustments");QFormLayout l(&d);for(auto k:{"brightness","contrast","saturation","gamma","hue"}){auto s=new QSlider(Qt::Horizontal);s->setRange(-100,100);s->setValue(int(get(k).toDouble()));connect(s,&QSlider::valueChanged,&d,[=,this](int n){cmd("set",k,QString::number(n));});auto reset=new QPushButton("Reset");connect(reset,&QPushButton::clicked,s,[s]{s->setValue(0);});auto row=new QWidget;auto h=new QHBoxLayout(row);h->setContentsMargins(0,0,0,0);h->addWidget(s);h->addWidget(reset);l.addRow(QString(k),row);}d.resize(420,180);d.exec();}
 void subtitles(){
  QDialog d(this);d.setWindowTitle("Download subtitles · OpenSubtitles");QVBoxLayout l(&d);QFormLayout form;QLineEdit query,lang("en"),season,episode;QCheckBox hi("Include hearing-impaired");query.setPlaceholderText("Automatic: file hash, then name");form.addRow("Title",&query);form.addRow("Languages",&lang);form.addRow("Season",&season);form.addRow("Episode",&episode);form.addRow(&hi);l.addLayout(&form);
  QPushButton search("Search"),download("Download selected");QListWidget results;QLabel message; l.addWidget(&search);l.addWidget(&results);l.addWidget(&download);l.addWidget(&message);
  const QString path=get("path"), original=path;QFutureWatcher<QString> watcher,down;download.setEnabled(false);
  connect(&search,&QPushButton::clicked,&d,[&]{search.setEnabled(false);download.setEnabled(false);results.clear();message.setText("Searching...");auto q=query.text(),la=lang.text(),s=season.text(),e=episode.text();bool h=hi.isChecked();watcher.setFuture(QtConcurrent::run([=]{return take(my_sub_search(path.toUtf8().constData(),q.toUtf8().constData(),la.toUtf8().constData(),s.toUtf8().constData(),e.toUtf8().constData(),h));}));});
  connect(&watcher,&QFutureWatcher<QString>::finished,&d,[&]{search.setEnabled(true);auto obj=QJsonDocument::fromJson(watcher.result().toUtf8()).object();message.setText(obj.value("error").toString());for(auto v:obj.value("data").toArray()){auto a=v.toObject().value("attributes").toObject();for(auto f:a.value("files").toArray()){auto file=f.toObject();auto item=new QListWidgetItem(a.value("language").toString()+" | "+file.value("file_name").toString()+" | "+QString::number(a.value("download_count").toInt()),&results);item->setData(Qt::UserRole,QString::number(file.value("file_id").toInteger()));}}if(results.count()){results.setCurrentRow(0);download.setEnabled(true);}else if(message.text().isEmpty())message.setText("No results");});
  connect(&download,&QPushButton::clicked,&d,[&]{if(!results.currentItem())return;auto id=results.currentItem()->data(Qt::UserRole).toString();download.setEnabled(false);message.setText("Downloading...");down.setFuture(QtConcurrent::run([=]{return take(my_sub_download(id.toUtf8().constData()));}));});
  connect(&down,&QFutureWatcher<QString>::finished,&d,[&]{download.setEnabled(true);auto obj=QJsonDocument::fromJson(down.result().toUtf8()).object();auto file=obj.value("path").toString();if(!file.isEmpty()&&get("path")==original){cmd("sub-add",file,"select");message.setText("Downloaded and selected");}else message.setText(file.isEmpty()?obj.value("error").toString():"Downloaded; media changed");});
  d.resize(640,440);d.exec();watcher.waitForFinished();down.waitForFinished();
 }
 static QString stamp(double t){int n=qMax(0,int(t));return QString("%1:%2:%3").arg(n/3600).arg(n/60%60,2,10,QChar('0')).arg(n%60,2,10,QChar('0'));}
 void tick(){auto h=static_cast<mpv_handle*>(my_handle(p));while(mpv_wait_event(h,0)->event_id!=MPV_EVENT_NONE){}auto msg=take(my_poll(p));auto title=get("media-title");setWindowTitle(title.isEmpty()?"myvid":title+" · myvid");auto pos=get("time-pos").toDouble(),dur=get("duration").toDouble();if(!seeking){QSignalBlocker b(seek);seek->setValue(dur>0?int(pos/dur*10000):0);}time->setText(stamp(pos)+" / "+stamp(dur));play->setText(get("pause")=="yes"?"Play":"Pause");{QSignalBlocker b(volume);volume->setValue(int(get("volume").toDouble()));}status->setText(msg.isEmpty()?get("hwdec-current")+"  "+get("speed")+"x":msg);}
public:
 Window(void* p):p(p){setWindowTitle("myvid");resize(960,600);auto root=new QWidget;auto layout=new QVBoxLayout(root);layout->setContentsMargins(0,0,0,0);layout->setSpacing(0);video=new Video(static_cast<mpv_handle*>(my_handle(p)));layout->addWidget(video,1);bar=new QWidget;auto controls=new QVBoxLayout(bar);controls->setContentsMargins(8,4,8,4);seek=new QSlider(Qt::Horizontal);seek->setRange(0,10000);seek->setFocusPolicy(Qt::NoFocus);controls->addWidget(seek);auto row=new QHBoxLayout;controls->addLayout(row);
  auto button=[&](QString text,std::function<void()> f){auto b=new QPushButton(text);b->setFocusPolicy(Qt::NoFocus);row->addWidget(b);connect(b,&QPushButton::clicked,this,f);return b;};
  button("Open",[this]{auto files=QFileDialog::getOpenFileNames(this,"Open media");open(files.join("\n"));});button("URLs",[this]{paste();});button("Prev",[this]{cmd("playlist-prev","force");});play=button("Play",[this]{cmd("cycle","pause");});button("Next",[this]{cmd("playlist-next","force");});time=new QLabel;row->addWidget(time);row->addStretch();status=new QLabel;row->addWidget(status);button("Subtitles",[this]{subtitles();});button("Add sub",[this]{auto f=QFileDialog::getOpenFileName(this,"Subtitle");if(!f.isEmpty())cmd("sub-add",f,"select");});button("Video",[this]{adjustments();});volume=new QSlider(Qt::Horizontal);volume->setRange(0,100);volume->setMaximumWidth(90);volume->setFocusPolicy(Qt::NoFocus);row->addWidget(volume);layout->addWidget(bar);setCentralWidget(root);
  connect(seek,&QSlider::sliderPressed,this,[this]{seeking=true;});connect(seek,&QSlider::sliderReleased,this,[this]{seeking=false;cmd("seek",QString::number(seek->value()/100.0),"absolute-percent+exact");});connect(volume,&QSlider::valueChanged,this,[this](int n){cmd("set","volume",QString::number(n));});
  key(Qt::Key_Right,[this]{cmd("seek","5","relative");});key(Qt::Key_Left,[this]{cmd("seek","-5","relative");});key(Qt::Key_Up,[this]{cmd("add","volume","5");});key(Qt::Key_Down,[this]{cmd("add","volume","-5");});key(Qt::Key_BracketLeft,[this]{cmd("add","sub-delay","-0.1");});key(Qt::Key_BracketRight,[this]{cmd("add","sub-delay","0.1");});key(Qt::Key_S,[this]{cmd("set","speed",QString::number(qMax(0.1,get("speed").toDouble()-0.1),'f',1));});key(Qt::Key_D,[this]{cmd("set","speed",QString::number(qMin(10.0,get("speed").toDouble()+0.1),'f',1));});key(Qt::Key_J,[this]{cmd("cycle","sid");});key(Qt::Key_K,[this]{cmd("cycle","aid");});key(Qt::Key_L,[this]{cmd("cycle","vid");});key(Qt::Key_Space,[this]{cmd("cycle","pause");});key(QKeySequence::Paste,[this]{paste();});key(Qt::Key_F,[this]{if(isFullScreen()){showNormal();bar->show();}else{bar->hide();showFullScreen();}});key(Qt::Key_Escape,[this]{if(isFullScreen()){showNormal();bar->show();}});
  setAcceptDrops(true);connect(&timer,&QTimer::timeout,this,[this]{tick();});timer.start(250);video->setFocus();
 }
 void dragEnterEvent(QDragEnterEvent* e)override{if(e->mimeData()->hasUrls()||e->mimeData()->hasText())e->acceptProposedAction();}
 void dropEvent(QDropEvent* e)override{QStringList s;for(auto u:e->mimeData()->urls())s<< (u.isLocalFile()?u.toLocalFile():u.toString());open(s.isEmpty()?e->mimeData()->text():s.join("\n"));e->acceptProposedAction();}
 void initial(const QStringList& s){open(s.join("\n"));}
 void selftest(const QString& file){
  open(file);
  auto elapsed=new QElapsedTimer;elapsed->start();
  auto check=new QTimer(this);
  connect(check,&QTimer::timeout,this,[this,check,elapsed]{
   double pos=get("time-pos").toDouble();
   if(pos>0.5&&get("video-params/w").toInt()>0){
    cmd("set","speed","1.3");cmd("set","sub-delay","0.2");cmd("set","saturation","15");cmd("seek","2","absolute+exact");
    check->stop();
    if(qEnvironmentVariableIsSet("MYVID_TEST_SCREENSHOT")){grab().save(qEnvironmentVariable("MYVID_TEST_SCREENSHOT"));}
    QTimer::singleShot(1200,this,[this,elapsed]{
     bool ok=get("time-pos").toDouble()>2&&get("speed").toDouble()>1.29&&get("sub-delay").toDouble()>0.19&&get("saturation").toDouble()==15&&get("audio-pitch-correction")=="yes"&&get("sid")!="no"&&!get("sid").isEmpty();
     fprintf(stderr,"SELFTEST %d position=%s hwdec=%s video=%s audio=%s subtitle=%s speed=%s delay=%s saturation=%s pitch=%s\n",ok,qPrintable(get("time-pos")),qPrintable(get("hwdec-current")),qPrintable(get("video-params/w")),qPrintable(get("audio-codec")),qPrintable(get("sid")),qPrintable(get("speed")),qPrintable(get("sub-delay")),qPrintable(get("saturation")),qPrintable(get("audio-pitch-correction")));
     delete elapsed;QCoreApplication::exit(ok?0:2);
    });
   }else if(elapsed->elapsed()>15000){qWarning().noquote()<<"SELFTEST timeout"<<get("path")<<get("idle-active")<<get("video-params/w");check->stop();delete elapsed;QCoreApplication::exit(3);}
  });check->start(100);
 }
};
int main(int argc,char** argv){QApplication app(argc,argv);std::setlocale(LC_NUMERIC,"C");app.setApplicationName("myvid");app.setStyle("Fusion");QPalette pal;pal.setColor(QPalette::Window,QColor(28,28,28));pal.setColor(QPalette::WindowText,Qt::white);pal.setColor(QPalette::Base,QColor(18,18,18));pal.setColor(QPalette::Text,Qt::white);pal.setColor(QPalette::Button,QColor(45,45,45));pal.setColor(QPalette::ButtonText,Qt::white);pal.setColor(QPalette::Highlight,QColor(80,110,160));app.setPalette(pal);void* p=my_new();if(!p)return 1;int rc;{Window w(p);w.show();QTimer::singleShot(0,&w,[&]{if(app.arguments().size()==3&&app.arguments()[1]=="--self-test")w.selftest(app.arguments()[2]);else w.initial(app.arguments().mid(1));});rc=app.exec();}my_drop(p);return rc;}
