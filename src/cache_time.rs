//! Bounded, source-local timestamp observations. Byte density is not media
//! time: unobserved or unindexed bytes have no claim on a temporal stripe.
use std::collections::VecDeque;
pub(crate) const MAX_RANGES:usize=8;
const PACKETS:usize=512;
const INDEX_LIMIT:usize=4096;

pub(crate) type Bytes=(u64,u64); // half-open
#[derive(Clone,Copy,Debug,Default,PartialEq)]
pub(crate) struct TimeRange{pub start:f64,pub end:f64}
#[derive(Clone,Copy,Debug)]
pub(crate) struct Observation{pub bytes:Bytes,pub time:TimeRange}
#[derive(Clone,Copy,Debug)]
pub(crate) struct IndexPoint{pub pos:u64,pub time:f64}
#[derive(Clone,Debug,Default)]
pub(crate) struct Projection{
    ranges:[TimeRange;MAX_RANGES],count:usize,
    pub complete:bool,
    // Actual observed packet at the playback sample, not a seek promise.
    pub current:Option<(TimeRange,bool)>,
}
impl Projection {
    pub fn ranges(&self)->&[TimeRange]{&self.ranges[..self.count]}
    pub fn insert(&mut self,mut range:TimeRange,duration:f64){
        if !range.start.is_finite()||!range.end.is_finite()||!duration.is_finite()||duration<=0.{return}
        range.start=range.start.clamp(0.,duration);range.end=range.end.clamp(0.,duration);
        if range.end<=range.start{return}
        // The common contiguous packet/index run expands its sole range.
        // This is the same union as removing and reinserting that range,
        // without shifting the bounded range array for every packet.
        if self.count==1 {
            let old=self.ranges[0];
            if old.end+1e-6>=range.start&&range.end+1e-6>=old.start {
                self.ranges[0]=TimeRange{start:range.start.min(old.start),end:range.end.max(old.end)};
                return
            }
        }
        // Keep only the largest bounded set; never bridge an unknown gap.
        let mut i=0;
        while i<self.count{
            let old=self.ranges[i];
            if old.end+1e-6>=range.start&&range.end+1e-6>=old.start{
                range.start=range.start.min(old.start);range.end=range.end.max(old.end);
                self.count-=1;self.ranges.copy_within(i+1..=self.count,i);
                continue
            }
            i+=1
        }
        if self.count==MAX_RANGES {
            let i=(0..self.count).min_by(|&a,&b| (self.ranges[a].end-self.ranges[a].start)
                .total_cmp(&(self.ranges[b].end-self.ranges[b].start))).unwrap();
            if self.ranges[i].end-self.ranges[i].start>=range.end-range.start{return}
            self.count-=1;self.ranges.copy_within(i+1..=self.count,i);
        }
        let i=self.ranges[..self.count].partition_point(|old|old.start<range.start);
        self.ranges.copy_within(i..self.count,i+1);self.ranges[i]=range;self.count+=1;
    }
    fn subtract(&mut self,range:TimeRange,duration:f64){
        // A missing packet outside an already normalized sole stripe
        // cannot alter it. Keep the original reinsert path if duration
        // changed or any portion overlaps.
        if self.count==1 {
            let item=self.ranges[0];
            if duration.is_finite()&&duration>0.&&item.start>=0.&&item.end<=duration
                &&(item.start>=range.end||item.end<=range.start){return}
        }
        let old=self.ranges;let n=self.count;self.count=0;
        for item in old.into_iter().take(n){
            if item.start>=range.end||item.end<=range.start{self.insert(item,duration);}
            else{
                self.insert(TimeRange{start:item.start,end:item.end.min(range.start)},duration);
                self.insert(TimeRange{start:item.start.max(range.end),end:item.end},duration);
            }
        }
    }
    pub fn ensure_current(&mut self,duration:f64){
        let Some((range,true))=self.current else{return};
        if self.ranges().iter().any(|r|r.start<=range.start&&r.end>=range.end){return}
        if self.count==MAX_RANGES{
            let i=(0..self.count).min_by(|&a,&b|(self.ranges[a].end-self.ranges[a].start)
                .total_cmp(&(self.ranges[b].end-self.ranges[b].start))).unwrap();
            self.count-=1;self.ranges.copy_within(i+1..=self.count,i);
        }
        self.insert(range,duration);
    }
    pub fn whole(duration:f64)->Self{
        let mut out=Self::default();
        out.insert(TimeRange{start:0.,end:duration},duration);out.complete=out.count!=0;out
    }
}
pub(crate) fn contains(window:Bytes,packet:Bytes)->bool{
    window.0<=packet.0&&packet.0<packet.1&&packet.1<=window.1
}

#[derive(Default)]
pub(crate) struct Observations {
    stream:Option<usize>,points:VecDeque<Observation>,
}
impl Observations {
    pub fn note(&mut self,stream:usize,pos:isize,size:usize,pts:f64,duration:f64){
        if pos<0||size==0||!pts.is_finite()||!duration.is_finite()||duration<=0.||!(pts+duration).is_finite(){return}
        let Some(end)=(pos as u64).checked_add(size as u64)else{return};
        if self.stream!=Some(stream){self.points.clear();self.stream=Some(stream);}
        if self.points.capacity()==0{self.points=VecDeque::with_capacity(PACKETS);}
        if self.points.len()==PACKETS{self.points.pop_front();}
        self.points.push_back(Observation{bytes:(pos as u64,end),time:TimeRange{start:pts,end:pts+duration}});
    }
    pub fn probe(&self,stream:usize,at:f64)->Option<Observation>{
        if self.stream!=Some(stream)||!at.is_finite(){return None}
        // B-frames are not received in PTS order. Prefer a containing
        // observation, never extrapolate from the newest demux packet.
        // max_by breaks equal timestamps in favour of the last observation.
        self.points.iter().copied().filter(|p|p.time.start<=at+1e-6&&at<p.time.end)
            .max_by(|a,b|a.time.start.total_cmp(&b.time.start))
    }
    // An actual packet PTS takes precedence over an estimated index/DTS
    // interval. Do not shade a packet whose bytes are not in either sampled
    // window (there may be other unsampled cache islands: leave unknown).
    pub fn reconcile(&self,stream:usize,windows:&[Bytes],duration:f64,out:&mut Projection){
        if self.stream!=Some(stream){return}
        for p in &self.points {
            if windows.iter().any(|&window|contains(window,p.bytes)){continue}
            // Duplicate PTS and overlapping durations make a single retained
            // packet ambiguous. Do not let ensure_current repaint a hole.
            if let Some((current,true))=out.current {
                if current.start<p.time.end && p.time.start<current.end {
                    out.current=None;
                }
            }
            out.subtract(p.time,duration);
        }
        out.ensure_current(duration);
    }
    pub fn map(&self,stream:usize,windows:&[Bytes],duration:f64,out:&mut Projection){
        if self.stream!=Some(stream){return}
        for p in &self.points{if windows.iter().any(|&window|contains(window,p.bytes)){out.insert(p.time,duration);}}
    }
}

// FFmpeg's existing index is sorted by stream timestamp, not guaranteed by
// byte position for all files. The byte search is only a starting candidate:
// each consecutive local pair is checked before mapping, and nonmonotonic,
// sparse/discontinuous gaps are not bridged. Never read media or grow an index.
pub(crate) fn map_index(
    count:usize,mut get:impl FnMut(usize)->Option<IndexPoint>,
    window:Bytes,focus:f64,duration:f64,out:&mut Projection,
){
    if count<2||window.0>=window.1{return}
    let lower=|get:&mut dyn FnMut(usize)->Option<IndexPoint>,by_time:bool|->Option<usize>{
        let(mut a,mut b)=(0,count);
        while a<b{let i=a+(b-a)/2;let p=get(i)?;
            if if by_time{p.time<focus}else{p.pos<window.0}{a=i+1}else{b=i}}
        Some(a.min(count-1))
    };
    let Some(first)=lower(&mut get,false)else{return};
    let anchor=lower(&mut get,true).and_then(|i|get(i).map(|p|(i,p)))
        .filter(|(_,p)|window.0<=p.pos&&p.pos<window.1).map(|(i,_)|i);
    // For a long cached interval prefer the local region surrounding the
    // current position rather than exhaust the budget in distant history.
    let start=anchor.map_or(first,|i|first.min(i).max(i.saturating_sub(INDEX_LIMIT/2)));
    let stop=start.saturating_add(INDEX_LIMIT).min(count-1);
    let mut prev=get(start);
    for i in start+1..=stop{
        let next=get(i);
        if let (Some(a),Some(b))=(prev,next){
            if a.pos>=window.0&&a.pos<b.pos&&b.pos<=window.1
                && a.time.is_finite()&&b.time.is_finite()&&b.time>a.time&&b.time-a.time<=60.{
                out.insert(TimeRange{start:a.time,end:b.time},duration);
            }
            // A monotonic run has reached the far byte edge.
            if a.pos<b.pos&&a.pos>=window.1{break}
        }
        prev=next;
    }
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn vbr_positions_not_byte_fraction_and_eviction(){
        let mut map=Observations::default();
        // Huge earlier frames, tiny later frames. Decode order is not PTS order.
        map.note(2,0,1_000_000,0.,1.);
        map.note(2,1_000_000,100,2.,1.);
        map.note(2,1_000_100,100,1.,1.);
        let p=map.probe(2,1.5).unwrap();assert_eq!(p.bytes,(1_000_100,1_000_200));
        let mut out=Projection::default();map.map(2,&[(1_000_000,1_000_200)],3.,&mut out);
        assert_eq!(out.ranges(),&[TimeRange{start:1.,end:3.}]);
        let mut evicted=Projection::default();map.map(2,&[(1_000_000,1_000_100)],3.,&mut evicted);
        assert_eq!(evicted.ranges(),&[TimeRange{start:2.,end:3.}]);assert!(!contains((1_000_000,1_000_100),p.bytes));
        // A conservative index estimate must yield to an observed packet
        // whose payload is absent. The playhead itself is not the RAM stripe.
        let mut approximate=Projection::whole(3.);approximate.complete=false;
        approximate.current=Some((p.time,false));
        map.reconcile(2,&[(1_000_000,1_000_100)],3.,&mut approximate);
        assert_eq!(approximate.ranges(),&[TimeRange{start:2.,end:3.}]);
        assert!(map.probe(2,3.1).is_none());assert!(map.probe(1,1.5).is_none());
        for i in 0..600{map.note(2,i,1,i as f64+5.,1.);}
        assert_eq!(map.points.len(),PACKETS);assert!(map.probe(2,1.5).is_none());
    }
    #[test]
    fn index_is_local_conservative_and_vbr(){
        let entries=[IndexPoint{pos:0,time:0.},IndexPoint{pos:10000,time:1.},
            IndexPoint{pos:10010,time:2.},IndexPoint{pos:10020,time:3.},
            IndexPoint{pos:10030,time:4.},IndexPoint{pos:10040,time:100.}];
        let mut out=Projection::default();
        map_index(entries.len(),|i|entries.get(i).copied(),(10000,10040),2.,120.,&mut out);
        assert_eq!(out.ranges(),&[TimeRange{start:1.,end:4.}]);
        let mut out=Projection::default();let mut reads=0;
        map_index(1_000_000,|i|{reads+=1;Some(IndexPoint{pos:i as u64*10,time:i as f64})},
            (10000,9_000_000),500_000.,1_000_000.,&mut out);
        assert!(reads<=INDEX_LIMIT+80);assert!(out.ranges().iter().any(|r|r.start<500_000.&&r.end>500_000.));
    }
    #[test]
    fn unknown_gaps_and_reversed_entries_never_join(){
        let mut out=Projection::default();
        out.insert(TimeRange{start:1.,end:2.},10.);out.insert(TimeRange{start:3.,end:4.},10.);
        assert_eq!(out.ranges().len(),2);
        let entries=[IndexPoint{pos:100,time:0.},IndexPoint{pos:200,time:1.},
            IndexPoint{pos:150,time:2.},IndexPoint{pos:300,time:3.}];
        let mut out=Projection::default();
        map_index(entries.len(),|i|entries.get(i).copied(),(100,300),0.,3.,&mut out);
        assert_eq!(out.ranges(),&[TimeRange{start:0.,end:1.},TimeRange{start:2.,end:3.}]);
        assert_eq!(Projection::whole(5.).ranges(),&[TimeRange{start:0.,end:5.}]);
    }
    #[test]
    fn retained_current_cannot_restore_missing_packet_time(){
        for missing_start in [1.,1.5,2.] {
            for reverse in [false,true] {
                let mut observations=Observations::default();
                let mut packets=[(0,1.),(100,missing_start)];
                if reverse { packets.reverse(); }
                for (pos,pts) in packets { observations.note(2,pos,100,pts,1.); }
                let windows=[(0,100)];
                let probe=observations.probe(2,1.25).unwrap();
                let mut result=Projection::default();
                observations.map(2,&windows,3.,&mut result);
                result.current=Some((probe.time,contains(windows[0],probe.bytes)));
                observations.reconcile(2,&windows,3.,&mut result);
                if missing_start==1. {
                    assert!(result.ranges().is_empty());
                } else {
                    assert_eq!(result.ranges(),&[TimeRange{start:1.,end:missing_start}]);
                }
                if missing_start==2. {
                    assert_eq!(result.current,Some((probe.time,true)));
                } else {
                    assert!(!matches!(result.current,Some((_,true))));
                }
            }
        }
    }

    #[test]
    fn contiguous_insert_preserves_union_and_unknown_gap() {
        let mut p=Projection::default();
        p.insert(TimeRange{start:2.,end:3.},10.);
        p.current=Some((TimeRange{start:2.,end:2.5},true));
        p.insert(TimeRange{start:3.+0.5e-6,end:4.},10.);
        p.insert(TimeRange{start:1.,end:2.},10.);
        assert_eq!(p.ranges(),&[TimeRange{start:1.,end:4.}]);
        assert_eq!(p.current,Some((TimeRange{start:2.,end:2.5},true)));
        p.insert(TimeRange{start:4.+2e-6,end:5.},10.);
        assert_eq!(p.ranges(),&[TimeRange{start:1.,end:4.},TimeRange{start:4.+2e-6,end:5.}]);
        p.insert(TimeRange{start:3.,end:5.},10.);
        assert_eq!(p.ranges(),&[TimeRange{start:1.,end:5.}]);
        p.insert(TimeRange{start:f64::NAN,end:6.},10.);
        assert_eq!(p.ranges(),&[TimeRange{start:1.,end:5.}]);
    }
    #[test]
    fn outside_packet_keeps_stripe_but_duration_and_overlap_still_reconcile() {
        let mut p=Projection::default();
        p.insert(TimeRange{start:1.,end:5.},10.);
        for range in [TimeRange{start:0.,end:1.},TimeRange{start:5.,end:8.}] {
            p.subtract(range,10.);
            assert_eq!(p.ranges(),&[TimeRange{start:1.,end:5.}]);
        }
        // The unchanged range must still be revalidated when duration shrinks.
        p.subtract(TimeRange{start:7.,end:8.},4.);
        assert_eq!(p.ranges(),&[TimeRange{start:1.,end:4.}]);
        p.subtract(TimeRange{start:2.,end:3.},4.);
        assert_eq!(p.ranges(),&[TimeRange{start:1.,end:2.},TimeRange{start:3.,end:4.}]);
        p.subtract(TimeRange{start:3.,end:4.},4.);
        assert_eq!(p.ranges(),&[TimeRange{start:1.,end:2.}]);
        p.subtract(TimeRange{start:4.,end:5.},f64::NAN);
        assert!(p.ranges().is_empty());
    }
}
