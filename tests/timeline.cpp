#include "../ui/controls.hpp"
#include <cassert>
#include <thread>
#include <chrono>
using namespace std::chrono_literals;
int main(int argc,char**argv){
 QApplication app(argc,argv);Timeline t;t.resize(814,20);t.setDuration(10);
 // A ten-second video retains microseconds, not ten coarse slider jumps.
 t.setPositionSeconds(1.23456789);assert(std::abs(t.displayedSeconds()-1.23456789)<1e-8);
 const auto tick=t.sliderForSeconds(1.23456789);assert(std::abs(t.secondsForSlider(tick)-1.23456789)<1e-7);
 t.setPlaybackSample(2.0,true,2.2);std::this_thread::sleep_for(20ms);
 assert(t.displayedSeconds()>2.02&&t.displayedSeconds()<2.3);
 t.setPositionSeconds(3.123456789);std::this_thread::sleep_for(20ms);
 assert(std::abs(t.displayedSeconds()-3.123456789)<1e-8);
 // A mouse click aligns to frame 35 (23.976 CFR). The wire seek precedes
 // its possibly quantized PTS, but never the previous frame.
 const double fps=24000.0/1001.0; t.setFrameRate(fps,0.001);
 const auto frame=t.sliderForSeconds(35/fps+0.004);
 assert(std::abs(t.secondsForSlider(frame)-35/fps)<1e-10);
 assert(t.seekSecondsForSlider(frame)<=35/fps&&t.seekSecondsForSlider(frame)>34/fps);
 t.setFrameRate(0);assert(std::abs(t.secondsForSlider(frame)-(35/fps+0.004))<1e-7);
 // Actual mouse interaction must emit a frame-aligned seek position.
 t.setFrameRate(24.0,1.0/24000);double released=-1;
 QObject::connect(&t,&QSlider::sliderReleased,&t,[&]{released=t.secondsForSlider(t.sliderPosition());});
 const QPointF point(7.0+800.0*1.234/10.0,10.0);
 QMouseEvent press(QEvent::MouseButtonPress,point,point,Qt::LeftButton,Qt::LeftButton,Qt::NoModifier);
 QApplication::sendEvent(&t,&press);
 QMouseEvent release(QEvent::MouseButtonRelease,point,point,Qt::LeftButton,Qt::NoButton,Qt::NoModifier);
 QApplication::sendEvent(&t,&release);assert(std::abs(released-1.25)<1e-9);
 // The cache has independent painting even behind the played-through area.
 t.setPositionSeconds(5.0);
 auto render=[&]{QImage img(t.size(),QImage::Format_ARGB32_Premultiplied);img.fill(Qt::transparent);t.render(&img);return img;};
 QImage blank=render();t.setCacheWindow(1.25,4.75);QImage retained=render();
 assert(blank.pixel(167,15)!=retained.pixel(167,15));assert(blank.pixel(567,15)==retained.pixel(567,15));
 t.setCacheWindow(7.0,8.0);QImage moved=render();
 assert(moved.pixel(167,15)==blank.pixel(167,15));
 assert(moved.pixel(607,15)!=blank.pixel(607,15));
 t.setCacheWindow(0,0);QImage cleared=render();assert(cleared==blank);
 // Hover reports only a precise time and a useful, qualified cache state.
 QString hover;t.hint=[&](QWidget*,QPoint,const QString& text){hover=text;};
 auto move=[&](double seconds){QPointF point(7+800*seconds/10,10);QMouseEvent event(QEvent::MouseMove,point,point,Qt::NoButton,Qt::NoButton,Qt::NoModifier);QApplication::sendEvent(&t,&event);};
 t.setCacheWindow(1.25,4.75);t.setCacheHint("RAM cache");move(2.0);assert(hover=="0:02.000\nEstimated cache region (byte-based)");
 move(6.0);assert(hover=="0:06.000\nOutside estimated cache");t.setCacheHint("Reconnecting…");move(6.0);assert(hover=="0:06.000\nReconnecting…");
 t.setCacheWindow(1.25,4.75,true,false);auto fresh=render();
 t.setCacheWindow(1.25,4.75,true,true);t.setCacheHint("Cache sample delayed");auto stale=render();
 assert(fresh.pixel(167,15)!=stale.pixel(167,15));move(2.0);assert(hover=="0:02.000\nCache sample delayed");
 t.setCacheWindow(0,10,false,false);t.setCacheHint("RAM cache");move(2.0);assert(hover=="0:02.000\nCached");
 t.setCacheWindow(0,0);t.setCacheHint({});move(2.0);assert(hover=="0:02.000");
 t.setPlaybackSample(4.0,true,1);std::this_thread::sleep_for(300ms);
 assert(t.displayedSeconds()<=4.251); // no phantom advancement on stale sample
 return 0;
}
