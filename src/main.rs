use geo_types::{Point, Rect, coord};
use gpx::{Gpx, GpxVersion, Metadata, Track, TrackSegment, Waypoint, read};
use meshtastic::api::StreamApi;
use meshtastic::protobufs::{PortNum, Position, User, from_radio::PayloadVariant};
use meshtastic::{Message, utils};
use std::{
    collections::HashMap,
    fs::File,
    io::{BufReader, BufWriter},
    path::{Path, PathBuf},
};
use time::OffsetDateTime;

type Error = Box<dyn std::error::Error>;

#[tokio::main]
async fn main() -> Result<(), Error> {
    let mut meshnode = MeshNode::new()?;

    loop {
        let res = meshnode.listen().await;
        if let Ok(Ret::Normal) = res {
            break;
        }
    }

    Ok(())
}

enum Ret {
    Normal,
    Reinit,
}

struct MeshNode {
    peers: HashMap<u32, (User, Gpx)>,
    tracksdir: PathBuf,
}

impl MeshNode {
    pub fn new() -> Result<Self, Error> {
        #[allow(deprecated)]
        let tracksdir = std::env::home_dir()
            .unwrap()
            .join(".local/share/meshtastic/tracks");
        if !tracksdir.exists() {
            std::fs::create_dir_all(&tracksdir)?;
        }
        Ok(Self {
            peers: HashMap::new(),
            tracksdir,
        })
    }

    pub async fn listen(&mut self) -> Result<Ret, Error> {
        let stream_api = StreamApi::new();

        let available_ports = utils::stream::available_serial_ports()?;
        println!(
            "Available ports: {:?} connecting to the first one",
            available_ports
        );
        let filtered_ports = available_ports
            .iter()
            .filter(|p| p.find("ACM").is_some() || p.find("USB").is_some())
            .map(|p| p.clone())
            .collect::<Vec<String>>();
        let ports = if !filtered_ports.is_empty() {
            filtered_ports
        } else {
            available_ports
        };
        if ports.is_empty() {
            panic!("No meshtastic device connected");
        }
        let port = ports[0].clone();

        let serial_stream = utils::stream::build_serial_stream(port, None, None, None)?;
        let (mut decoded_listener, stream_api) = stream_api.connect(serial_stream).await;

        let config_id = utils::generate_rand_id();
        let stream_api = stream_api.configure(config_id).await?;

        // This loop can be broken with ctrl+c, or by unpowering the radio.
        while let Some(decoded) = decoded_listener.recv().await {
            if let Some(ref plv) = decoded.payload_variant {
                let res = self.payload_received(plv)?;
                if let Ret::Reinit = res {
                    return Ok(res);
                }
            } else {
                println!("  ignored (plv) -> {:?}", decoded);
            }
        }

        // Note that in this specific example, this will only be called when
        // the radio is disconnected, as the above loop will never exit.
        // Typically you would allow the user to manually kill the loop,
        // for example with tokio::select!.
        let _stream_api = stream_api.disconnect().await?;

        Ok(Ret::Normal)
    }

    fn payload_received(&mut self, plv: &PayloadVariant) -> Result<Ret, Error> {
        match plv {
            PayloadVariant::NodeInfo(nodeinfo) => {
                if let Some(user) = &nodeinfo.user {
                    self.set_peer_user(nodeinfo.num, user.clone())?;
                    if let Some(pos) = nodeinfo.position {
                        if let Some(trp) = Self::convert_trackpoint(&pos)? {
                            self.add_peer_pos(nodeinfo.num, trp);
                        }
                    }
                }
            }
            PayloadVariant::Packet(mpacket) => {
                if let Some(plv) = &mpacket.payload_variant {
                    if let meshtastic::protobufs::mesh_packet::PayloadVariant::Decoded(mdecoded) =
                        plv
                    {
                        let portnum = PortNum::try_from(mdecoded.portnum)?;
                        match portnum {
                            PortNum::NodeinfoApp => {
                                let user = User::decode(mdecoded.payload.as_slice())?;
                                self.set_peer_user(mpacket.from, user.clone())?;
                            }
                            PortNum::PositionApp => {
                                let pos = Position::decode(mdecoded.payload.as_slice())?;
                                if let Some(trp) = Self::convert_trackpoint(&pos)? {
                                    self.add_peer_pos(mpacket.from, trp);
                                }
                            }
                            PortNum::TextMessageApp => {
                                let msg = std::str::from_utf8(mdecoded.payload.as_slice())?;
                                println!("TextMessage: {msg}");
                            }
                            PortNum::TelemetryApp => println!("  ignoring TelemetryApp"),
                            _ => println!("  ignoring MeshPacket  {:?}", portnum),
                        }
                    }
                } else {
                    println!("  ignoring MeshPacket");
                }
            }
            PayloadVariant::FileInfo(_fileinfo) => println!("  ignoring FileInfo"),
            PayloadVariant::MyInfo(_myinfo) => println!("  ignoring MyNodeInfo"),
            PayloadVariant::Config(_config) => println!("  ignoring Config"),
            PayloadVariant::ConfigCompleteId(_config) => println!("  ignoring ConfigComplete"),
            PayloadVariant::LogRecord(_log) => println!("  ignoring LogRecord"),
            PayloadVariant::Rebooted(_log) => {
                println!("rebooted");
                return Ok(Ret::Reinit);
            }
            _ => println!("  ignored (plv) -> {:?}", plv),
        }
        Ok(Ret::Normal)
    }

    fn convert_trackpoint(pos: &Position) -> Result<Option<Waypoint>, Error> {
        if let Some(lon) = pos.longitude_i {
            if let Some(lat) = pos.latitude_i {
                let lon = lon as f64 * 1e-7;
                let lat = lat as f64 * 1e-7;

                let geo_coord = coord! { x: lon, y: lat };
                let geo_point: Point = geo_coord.into();
                let mut wp = Waypoint::new(geo_point);

                let utime = std::cmp::max(pos.time, pos.timestamp);
                let odt = OffsetDateTime::from_unix_timestamp(utime.into())?;
                let ti = gpx::Time::from(odt);
                wp.time = Some(ti);

                if let Some(speed) = pos.ground_speed {
                    wp.speed = Some(speed.into());
                }

                return Ok(Some(wp));
            }
        }

        Ok(None)
    }

    fn set_peer_user(&mut self, id: u32, user: User) -> Result<(), Error> {
        if let Some((_, gpx)) = self.peers.get(&id) {
            self.peers.insert(id, (user, gpx.clone()));
        } else {
            let today = chrono::offset::Local::now()
                .date_naive()
                .format("%Y-%m-%d")
                .to_string();
            let longuser = user
                .long_name
                .chars()
                .map(|c| if c.is_alphanumeric() { c } else { '_' })
                .collect::<String>();
            let filename = format!("{}_{}_{}.gpx", user.id, today, longuser);
            let filename = self.tracksdir.join(filename);

            let gpx = if filename.exists() {
                let file = File::open(&filename)?;
                let reader = BufReader::new(file);
                read(reader)?
            } else {
                let track_segment = TrackSegment { points: vec![] };
                let track = Track {
                    name: Some(longuser.clone()),
                    comment: None,
                    description: Some("Track from meshtastic".into()),
                    source: Some("https://meshtastic.org".into()),
                    links: vec![],
                    type_: None,
                    number: None,
                    segments: vec![track_segment],
                };
                Gpx {
                    version: GpxVersion::Gpx11,
                    creator: filename.to_str().map(|s| s.to_string()),
                    metadata: None,
                    waypoints: vec![],
                    tracks: vec![track],
                    routes: vec![],
                }
            };

            self.peers.insert(id, (user, gpx));
        }

        Ok(())
    }

    fn add_peer_pos(&mut self, id: u32, trp: Waypoint) {
        if let Some((user, gpx)) = self.peers.get_mut(&id) {
            println!("{:?} -> {}", trp.point(), user.long_name);
            if let Some(last) = gpx.tracks[0].segments[0].points.last() {
                if last.point() != trp.point() {
                    gpx.tracks[0].segments[0].points.push(trp);
                }
            } else {
                gpx.tracks[0].segments[0].points.push(trp);
            }
            Self::calculate_bounds(&mut *gpx);

            if let Some(_md) = &gpx.metadata {
                // this means we have non zero bounds
                if let Some(filename) = &gpx.creator {
                    let gpx_file = File::create(Path::new(&filename)).unwrap();
                    let buf = BufWriter::new(gpx_file);
                    gpx::write(&gpx, buf).unwrap();
                }
            }
        }
    }

    fn calculate_bounds(gpx: &mut Gpx) {
        let mut minp = gpx.tracks[0].segments[0].points[0].point();
        let mut maxp = minp.clone();

        gpx.tracks[0].segments[0].points.iter().for_each(|p| {
            let p = p.point();
            minp = coord!(x: min(p.x(), minp.x()), y: min(p.y(), minp.y())).into();
            maxp = coord!(x: max(p.x(), maxp.x()), y: max(p.y(), maxp.y())).into();
        });
        let bounds = Rect::<f64>::new(minp.as_ref().clone(), maxp.as_ref().clone());
        gpx.metadata = if bounds.min() != bounds.max() {
            Some(Metadata {
                description: Some("Track from meshtastic".into()),
                bounds: Some(bounds),
                ..Default::default()
            })
        } else {
            None
        };
    }
}

fn min(lhs: f64, rhs: f64) -> f64 {
    if lhs < rhs { lhs } else { rhs }
}

fn max(lhs: f64, rhs: f64) -> f64 {
    if lhs > rhs { lhs } else { rhs }
}
