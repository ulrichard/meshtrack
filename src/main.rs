use geo_types::{Point, coord};
use gpx::{Gpx, GpxVersion, Track, TrackSegment, Waypoint, read};
use meshtastic::api::StreamApi;
use meshtastic::protobufs::{Position, User, from_radio::PayloadVariant};
use meshtastic::utils;
use std::{
    fs::File,
    io::{BufReader, BufWriter},
};
use time::OffsetDateTime;

type Error = Box<dyn std::error::Error>;

#[tokio::main]
async fn main() -> Result<(), Error> {
    let stream_api = StreamApi::new();

    let available_ports = utils::stream::available_serial_ports()?;
    println!(
        "Available ports: {:?} connecting to the first one",
        available_ports
    );
    let entered_port = available_ports[0].clone();

    let serial_stream = utils::stream::build_serial_stream(entered_port, None, None, None)?;
    let (mut decoded_listener, stream_api) = stream_api.connect(serial_stream).await;

    let config_id = utils::generate_rand_id();
    let stream_api = stream_api.configure(config_id).await?;

    // This loop can be broken with ctrl+c, or by unpowering the radio.
    while let Some(decoded) = decoded_listener.recv().await {
        //println!("Received: {:?}", decoded);
        if let Some(ref plv) = decoded.payload_variant {
            match plv {
                PayloadVariant::NodeInfo(nodeinfo) => {
                    if let Some(user) = &nodeinfo.user {
                        if let Some(pos) = nodeinfo.position {
                            position_received(&user, &pos)?;
                        } else {
                            println!("ignored (pos) ->  {:?}", decoded);
                        }
                    } else {
                        println!("ignored (user) ->  {:?}", decoded);
                    }
                }
                PayloadVariant::Packet(_mpacket) => println!("ignoring MeshPacket"),
                PayloadVariant::FileInfo(_fileinfo) => println!("ignoring FileInfo"),
                _ => println!("ignored (plv) -> {:?}", decoded),
            }
        } else {
            println!("ignored (plv) -> {:?}", decoded);
        }
    }

    // Note that in this specific example, this will only be called when
    // the radio is disconnected, as the above loop will never exit.
    // Typically you would allow the user to manually kill the loop,
    // for example with tokio::select!.
    let _stream_api = stream_api.disconnect().await?;

    Ok(())
}

fn position_received(user: &User, pos: &Position) -> Result<(), Error> {
    #[allow(deprecated)]
    let tracksdir = std::env::home_dir()
        .unwrap()
        .join(".local/share/meshtastic/tracks");
    if !tracksdir.exists() {
        std::fs::create_dir_all(&tracksdir)?;
    }
    let today = chrono::offset::Local::now()
        .date_naive()
        .format("%Y-%m-%d")
        .to_string();

    if let Some(trp) = convert_trackpoint(pos)? {
        println!("{:?} -> {}", trp.point(), user.long_name);
        let longuser = user
            .long_name
            .chars()
            .map(|c| if c.is_alphanumeric() { c } else { '_' })
            .collect::<String>();
        let filename = format!("{}_{}_{}.gpx", user.id, today, longuser);
        let filename = tracksdir.join(filename);

        let mut gpx = if filename.exists() {
            let file = File::open(&filename)?;
            let reader = BufReader::new(file);
            read(reader)?
        } else {
            let track_segment = TrackSegment { points: vec![] };
            let track = Track {
                name: Some(longuser),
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
                creator: Some("meshtrack".into()),
                metadata: None,
                waypoints: vec![],
                tracks: vec![track],
                routes: vec![],
            }
        };

        gpx.tracks[0].segments[0].points.push(trp);

        let gpx_file = File::create(&filename).unwrap();
        let buf = BufWriter::new(gpx_file);
        gpx::write(&gpx, buf).unwrap();
    } else {
        println!("ignored (pos) -> user: {} pos {:?}", user.long_name, pos);
    }

    Ok(())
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

/*
Received: FromRadio {
  id: 0,
  payload_variant: Some(NodeInfo(NodeInfo {
    num: 4145947096,
    user: Some(User {
      id: "!f71e21d8",
      long_name: "Panorama router",
      short_name: "pano",
      macaddr: [48, 198, 247, 30, 33, 216],
      hw_model: Tbeam,
      is_licensed: false,
      role: Client,
      public_key: [68, 97, 153, 25, 159, 145, 78, 180, 103, 158, 39, 35, 149, 246, 48, 116, 219, 42, 84, 179, 169, 85, 242, 103, 124, 226, 0, 134, 42, 161, 20, 61]
    }),
    position: Some(Position {
      latitude_i: Some(470040000),
      longitude_i: Some(86038000),
      altitude: Some(500),
      time: 1757330649,
      location_source: LocManual,
      altitude_source: AltUnset,
      timestamp: 0,
      timestamp_millis_adjust: 0,
      altitude_hae: None,
      altitude_geoidal_separation: None,
      pdop: 0,
      hdop: 0,
      vdop: 0,
      gps_accuracy: 0,
      ground_speed: None,
      ground_track: None,
      fix_quality: 0,
      fix_type: 0,
      sats_in_view: 0,
      sensor_id: 0,
      next_update: 0,
      seq_number: 0,
      precision_bits: 0
    }),
    snr: 11.5,
    last_heard: 1760946739,
    device_metrics: Some(DeviceMetrics {
      battery_level: Some(101),
      voltage: Some(-0.001),
      channel_utilization: Some(3.8416665),
      air_util_tx: Some(0.23544444),
      uptime_seconds: Some(184207)
    }),
    channel: 0,
    via_mqtt: false,
    hops_away: Some(0),
    is_favorite: false,
    is_ignored: false
  }))
}
*/
