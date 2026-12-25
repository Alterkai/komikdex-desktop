<?php
/** What the app needs to copy the chapters of this site to a computer. */

defined( 'ABSPATH' ) || exit;

/** Addresses of the pages in the text of a chapter, as they stand there. */
function kdx_pages( $html ) {
	if ( ! preg_match_all( '/<img\b(?:[^>"\']|"[^"]*"|\'[^\']*\')*>/i', $html, $tags ) ) {
		return array();
	}
	$pages = array();
	foreach ( $tags[0] as $tag ) {
		$found = array();
		preg_match_all( '/\s(data-src|data-lazy-src|src)\s*=\s*(?:"([^"]*)"|\'([^\']*)\'|([^\s>"\']+))/i', $tag, $sources, PREG_SET_ORDER );
		foreach ( $sources as $source ) {
			$found[ strtolower( $source[1] ) ] = trim( html_entity_decode( end( $source ), ENT_QUOTES | ENT_HTML5, 'UTF-8' ) );
		}
		// Where pages load late, `src` is only a placeholder.
		foreach ( array( 'data-src', 'data-lazy-src', 'src' ) as $name ) {
			if ( ! empty( $found[ $name ] ) && 0 !== stripos( $found[ $name ], 'data:' ) ) {
				$pages[] = $found[ $name ];
				break;
			}
		}
	}
	return $pages;
}

/** Null when the app could not load it: it takes only https, except from itself. */
function kdx_page_url( $source ) {
	if ( 0 === strpos( $source, '//' ) ) {
		$source = kdx_scheme() . ':' . $source;
	} elseif ( 0 === strpos( $source, '/' ) ) {
		$home   = wp_parse_url( home_url() );
		$source = kdx_scheme() . '://' . $home['host'] . ( isset( $home['port'] ) ? ':' . $home['port'] : '' ) . $source;
	}
	$host = wp_parse_url( $source, PHP_URL_HOST );
	if ( ! $host || ! preg_match( '#^https?://#i', $source ) ) {
		return null;
	}
	return in_array( $host, array( 'localhost', '127.0.0.1' ), true ) ? $source : preg_replace( '#^http://#i', 'https://', $source );
}

/** Someone else's draft is not for everyone who may upload. */
function kdx_may_copy( $post ) {
	return ( 'publish' === $post->post_status && '' === $post->post_password ) || current_user_can( 'edit_post', $post->ID );
}

function kdx_describe_chapter( $post, $series, $number, $manga_title ) {
	$pages  = kdx_pages( $post->post_content );
	$number = kdx_number( $number );
	$title  = kdx_plain( $post->post_title );
	$start  = strtr(
		get_option( 'kdx_title', '{manga} Chapter {nomor}' ),
		array(
			'{manga}' => kdx_plain( $manga_title ),
			'{nomor}' => kdx_number_text( (float) $number ),
		)
	) . ' - ';
	return array(
		'id'         => (string) $post->ID,
		'mangaId'    => (string) $series,
		'number'     => null === $number ? 0 : $number,
		// Only what `kdx_chapter_title` added; the rest is the name of the manga again.
		'title'      => 0 === strpos( $title, $start ) ? substr( $title, strlen( $start ) ) : null,
		'groupId'    => KDX_GROUP,
		'version'    => hash( 'sha256', implode( "\n", $pages ) ),
		'pages'      => $pages,
	);
}

function kdx_library() {
	global $wpdb;
	kdx_require_theme();
	$statuses = "'" . implode( "','", KDX_VISIBLE ) . "'";
	$titles   = array();
	foreach ( $wpdb->get_results( $wpdb->prepare( "SELECT ID, post_title FROM $wpdb->posts WHERE post_type = %s AND post_status IN ($statuses)", KDX_MANGA ) ) as $row ) { // phpcs:ignore
		$titles[ (int) $row->ID ] = $row->post_title;
	}
	$chapters = array();
	$last     = 0;
	do {
		// The texts of all chapters at once could be more than PHP may hold.
		$rows = $wpdb->get_results(
			$wpdb->prepare(
				"SELECT post.ID, post.post_title, post.post_content, post.post_status, post.post_password,
					MIN(series.meta_value) AS series, MIN(number.meta_value) AS number
				FROM $wpdb->posts post
				JOIN $wpdb->postmeta series ON series.post_id = post.ID AND series.meta_key = %s
				LEFT JOIN $wpdb->postmeta number ON number.post_id = post.ID AND number.meta_key = %s
				WHERE post.ID > %d AND post.post_type = 'post' AND post.post_status IN ($statuses)
				GROUP BY post.ID ORDER BY post.ID LIMIT 200", // phpcs:ignore
				KDX_SERIES,
				KDX_NUMBER,
				$last
			)
		);
		foreach ( $rows as $row ) {
			$last   = (int) $row->ID;
			$series = (int) $row->series;
			if ( ! isset( $titles[ $series ] ) || ! kdx_may_copy( $row ) ) {
				continue;
			}
			$chapter               = kdx_describe_chapter( $row, $series, $row->number, $titles[ $series ] );
			$chapter['pages']      = count( $chapter['pages'] );
			$chapter['heavyPages'] = 0;
			if ( $chapter['pages'] ) {
				$chapters[] = $chapter;
			}
		}
	} while ( count( $rows ) === 200 );

	$titles = array_map( 'kdx_plain', array_intersect_key( $titles, array_flip( array_column( $chapters, 'mangaId' ) ) ) );
	natcasesort( $titles );
	$order = array_flip( array_keys( $titles ) );
	usort(
		$chapters,
		function ( $a, $b ) use ( $order ) {
			return array( $order[ $a['mangaId'] ], $a['number'], (int) $a['id'] ) <=> array( $order[ $b['mangaId'] ], $b['number'], (int) $b['id'] );
		}
	);
	$mangas = array();
	foreach ( $titles as $id => $title ) {
		$mangas[] = array(
			'id'    => (string) $id,
			'title' => $title,
		);
	}
	return array(
		'canOptimize' => false,
		'mangas'      => $mangas,
		'groups'      => array( kdx_group() ),
		'chapters'    => $chapters,
	);
}

function kdx_library_chapter( $id ) {
	$post   = get_post( $id );
	$series = $post ? (int) get_post_meta( $id, KDX_SERIES, true ) : 0;
	$manga  = $series ? get_post( $series ) : null;
	if ( ! $manga || KDX_MANGA !== $manga->post_type || 'post' !== $post->post_type || ! in_array( $post->post_status, KDX_VISIBLE, true ) || ! kdx_may_copy( $post ) ) {
		throw new KDX_Error( 404, 'Chapternya tidak ditemukan.' );
	}
	$chapter          = kdx_describe_chapter( $post, $series, get_post_meta( $id, KDX_NUMBER, true ), $manga->post_title );
	$chapter['pages'] = array_map(
		function ( $source ) {
			return array(
				'entry' => $source,
				'url'   => kdx_page_url( $source ),
			);
		},
		$chapter['pages']
	);
	return $chapter;
}

function kdx_manga_details( $manga ) {
	// The title alone is in the search too, so that nobody adds it twice.
	if ( ! kdx_may_copy( $manga ) ) {
		return array(
			'id'    => (string) $manga->ID,
			'title' => kdx_plain( $manga->post_title ),
		);
	}
	$genres = taxonomy_exists( 'genres' ) ? wp_get_post_terms( $manga->ID, 'genres', array( 'fields' => 'names' ) ) : array();
	return array(
		'id'          => (string) $manga->ID,
		'title'       => kdx_plain( $manga->post_title ),
		'description' => kdx_plain( $manga->post_content ),
		'genres'      => is_wp_error( $genres ) ? array() : $genres,
		'coverUrl'    => get_the_post_thumbnail_url( $manga, 'full' ) ?: null,
	);
}
