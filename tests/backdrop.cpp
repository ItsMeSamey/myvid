#include "../ui/backdrop.hpp"
#include <cassert>
#include <cstdio>
class Stripes:public QWidget{
public:using QWidget::QWidget;bool changed=false;
protected:void paintEvent(QPaintEvent*)override{
 QPainter p(this);if(changed){p.fillRect(rect(),Qt::yellow);return;}for(int i=0;i<width();i+=4)p.fillRect(QRect(i,0,4,height()),i%8?Qt::red:Qt::blue);
}
};
int main(int argc,char**argv){
 QApplication app(argc,argv);QWidget parent;parent.resize(420,210);parent.setStyleSheet("background:#00ff00");Stripes lower(&parent);lower.setGeometry(10,10,400,180);lower.show();parent.show();
 auto baseline=parent.grab().toImage();auto* effect=new OverlapBlur(&lower);lower.setGraphicsEffect(effect);
 QPainterPath mask;mask.addRoundedRect(QRectF(80,20,220,130),8,8);effect->setOverlap(mask);QCoreApplication::processEvents();
 auto image=parent.grab().toImage();
 assert(effect->builds()>0);assert(effect->sampleSize().width()<=192&&effect->sampleSize().height()<=128);
 // Outside the overlapping rounded mask, exact source pixels remain.
 assert(baseline.pixel(20,40)==image.pixel(20,40));assert(baseline.pixel(90,30)==image.pixel(90,30));
 int before=0,after=0;
 for(int x=111;x<280;x++){before+=std::abs(qRed(baseline.pixel(x,80))-qRed(baseline.pixel(x-1,80)));after+=std::abs(qRed(image.pixel(x,80))-qRed(image.pixel(x-1,80)));}
 fprintf(stderr,"stacked crop contrast %d -> %d, builds=%u, sample=%dx%d\n",before,after,effect->builds(),effect->sampleSize().width(),effect->sampleSize().height());
 assert(before>1000&&after<before/4);
 const auto oldBuilds=effect->builds();effect->setOverlap(mask.united(mask));QCoreApplication::processEvents();assert(parent.grab().toImage()==image&&effect->builds()==oldBuilds);lower.changed=true;lower.update();QCoreApplication::processEvents();
 auto updated=parent.grab().toImage();fprintf(stderr,"changed builds %u -> %u, pixels %08x -> %08x, outer %08x\n",oldBuilds,effect->builds(),image.pixel(160,80),updated.pixel(160,80),updated.pixel(20,40));assert(effect->builds()>oldBuilds);assert(updated.pixel(160,80)!=image.pixel(160,80));
 lower.changed=false;lower.update();QCoreApplication::processEvents();
 effect->setOverlap({});QCoreApplication::processEvents();assert(effect->sampleSize().isEmpty());
 assert(parent.grab().toImage()==baseline);
 // Composited path renders original premultiplied lower pixels into the
 // GPU-input crop, then omits them from the backing store only in the
 // overlap. The GPU result will supply this region, not a second tint.
 QImage captured;QRect capturedRect;
 effect->setComposite([&](QRect crop,const QImage& pixels){capturedRect=crop;captured=pixels;return true;});
 effect->setOverlap(mask,24);QCoreApplication::processEvents();
 auto clipped=parent.grab().toImage();
 assert(!captured.isNull()&&capturedRect.contains(QPoint(80,20)));
 fprintf(stderr,"clip pixel=%08x background=%08x\n",clipped.pixel(160,80),clipped.pixel(0,0));assert(clipped.pixel(160,80)==clipped.pixel(0,0));
 assert(clipped.pixel(20,40)==baseline.pixel(20,40));
 assert(clipped.pixel(90,30)==baseline.pixel(90,30));
 // Resize the lower source before the layout updates the old overlap
 // mask. It no longer intersects even the mask's expanded crop.
 // The composite must retire the old sampled pixels, not submit a stale
 // image with an empty destination. Re-growing must rebuild fresh pixels.
 const auto beforeResize=effect->builds();
 unsigned retired=0;
 effect->setComposite([&](QRect crop,const QImage& pixels){capturedRect=crop;captured=pixels;if(crop.isEmpty()&&pixels.isNull())++retired;return true;});
 lower.setGeometry(10,10,20,10);lower.update();QCoreApplication::processEvents();parent.grab();
 assert(retired>0&&capturedRect.isEmpty()&&captured.isNull());
 lower.changed=true;lower.setGeometry(10,10,400,180);lower.update();QCoreApplication::processEvents();parent.grab();
 assert(effect->builds()>beforeResize&&!capturedRect.isEmpty()&&!captured.isNull());
 assert(captured.pixel(captured.width()/2,captured.height()/2)==qRgb(255,255,0));
 lower.changed=false;lower.update();QCoreApplication::processEvents();
 effect->setOverlap({});QCoreApplication::processEvents();assert(parent.grab().toImage()==baseline);
 fprintf(stderr,"composite capture %dx%d; original lower pixels omitted from overlap only\n",captured.width(),captured.height());
}
